use crate::abi::bm::SIFT_SEG_IMMUTABLE;
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::{sift_cpg_cstr_to_text, sift_cpg_mcxt_current, sift_cpg_pfree};
use crate::common::host_out;
use crate::core::SiftColBatchC;
use crate::core::order_bound::sift_colk_unit_rows;
use crate::maint::inspect_orch::{SiftIndexStatsC, sift_rs_maint_stats_scan};
use crate::maint::merge::orch::{begin_colw_with_fill, sift_rs_maint_set_unordered};
use crate::maint::ops::{sift_cpg_mnt_is_ov_cb, sift_cpg_mnt_pagg_rewrite_cb};
use crate::maint::{
    maint_after_build, maint_merge_workers, sift_rs_maint_overlay_rows, sift_rs_maint_reindex_wanted,
    sift_rs_maint_unit_floor_applies,
};
use crate::order::sift_rs_colk_write;
use crate::pagg::types::SiftCPaggSpecC;
use crate::pg::mcxt::host_mcxt_delete;
use crate::root::am::sift_col_format_minor;
use crate::seg_write::finish::sift_rs_colw_finish;
use crate::seg_write::types::{sift_colw_rows, sift_colw_set_index_rows};
use crate::seg_write::{sift_rs_colw_add, sift_rs_colw_set_keyed, sift_rs_colw_set_preagg};
use crate::table::col::api::SiftColSchema;
use crate::wbuf::SIFT_SEG_WBUF_SEALED;
use crate::wbuf::stream::{
    SiftCWbufStreamC, sift_cwbuf_stream_batches, sift_cwbuf_stream_kinds_exact, sift_cwbuf_stream_rows,
    sift_rs_cwbuf_stream_collect, sift_rs_cwbuf_stream_next,
};
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::{HostCallInfo, HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{McxtOps, McxtRef};
use std::ffi::CString;
static WORKER_WORKED: AtomicBool = AtomicBool::new(false);
use crate::abi::consts::{SIFT_DIR_POLICY_MAX, SIFT_STEP_DONE};
use crate::abi::consts_shared::SIFT_SHRINK_OPEN;
use crate::bm25::pg_b::maint::SIFT_STEP_FAILED;
use crate::consts::{SIFT_SEG_ROOTS, SIFT_SEG_XPENDING, SIFT_STEP_IDLE};
fn text(value: &[u8]) -> Result<usize, SiftError> {
    host_out(0, |out, err| unsafe { sift_cpg_cstr_to_text(value.as_ptr().cast(), value.len() as c_int, out, err) })
}
use super::worker_dispatch as worker;
use crate::col::pg_prim::sift_cpg_dir_free;
use worker::{IndexCall, InspectedIndex};
fn dir_read(index: &HostRel, col_dir: bool) -> Result<worker::WorkerDirectory, SiftError> {
    unsafe { worker::read_directory(index, col_dir) }
}
/// Why the server does not maintain an index now, as an array of texts.
fn maintenance_blockers(status: &worker::IndexStatus<'_>) -> Result<usize, SiftError> {
    let mut blockers = Vec::with_capacity(4);
    if !status.async_on {
        blockers.push(text(b"sift.async_maintenance is off")?);
    }
    if status.recovery {
        blockers.push(text(b"standby")?);
    }
    if status.temporary {
        blockers.push(text(b"temporary table")?);
    }
    if let Some(why) = status.rewrite
        && unsafe { sift_rs_maint_reindex_wanted(why.as_ptr()) }
    {
        let (why, name) = (why.to_string_lossy(), status.name.to_string_lossy());
        blockers.push(text(format!("REINDEX recommended ({why}): the server does not rewrite an index by itself, REINDEX INDEX CONCURRENTLY {name} does").as_bytes())?);
    }
    let (first, count) = (blockers.as_ptr(), blockers.len() as i64);
    let array = crate::leaf::pg::run(|eb| unsafe { crate::leaf::pg::raw::construct_array(first.cast(), count, eb) })?;
    Ok(array as usize)
}
pub(crate) fn maint_sql_impl(which: c_int, fcinfo: *mut HostCallInfo) -> Result<usize, SiftError> {
    let call = IndexCall::new(unsafe { &*fcinfo });
    let relid = call.index_id();
    match which {
        0 => {
            let index = InspectedIndex::open(relid, None)?;
            index.rewrite_reason()?.map_or_else(|| Ok(call.null()), |why| text(why.to_bytes()))
        }
        1 => {
            let index = InspectedIndex::open(relid, None)?;
            let s = index.status()?;
            let [vacuumed, changed, threshold] = s.table.unwrap_or_default();
            let blockers = maintenance_blockers(&s)?;
            let why = s.rewrite.map_or(Ok(0), |why| text(why.to_bytes()))?;
            let (table, requested) = (s.table.is_some(), s.requested_at);
            call.record(
                [
                    s.heap as usize,
                    vacuumed as usize,
                    changed as usize,
                    threshold as usize,
                    why,
                    requested as usize,
                    blockers,
                ],
                [false, !table || vacuumed == 0, !table, !table, s.rewrite.is_none(), requested == 0, false],
            )
        }
        2 => Ok(usize::from(worker::sql_maintain_run(relid)?)),
        3 => {
            let index = InspectedIndex::open_for_repair(relid)?;
            let rows = call.rows()?;
            index.repair(&index.directory(false)?, call.flag(1), rows)?;
            Ok(0)
        }
        4 => {
            let index = InspectedIndex::open(relid, Some(c"index_info"))?;
            let dir = index.directory(true)?;
            let size = index.size(&dir)?;
            let mut nulls = [false; 16];
            nulls[12] = size.busy.is_none();
            call.record(
                [
                    dir.nblocks as usize,
                    dir.high_water as usize,
                    size.free_blocks[0] as usize,
                    size.free_blocks[1] as usize,
                    size.free_blocks[2] as usize,
                    dir.nsegs as usize,
                    SIFT_DIR_POLICY_MAX as usize,
                    size.rows as usize,
                    size.bytes as usize,
                    size.units as usize,
                    size.buffers as usize,
                    size.columns as usize,
                    usize::from(size.busy.unwrap_or(false)),
                    text(size.simd.to_bytes())?,
                    size.preagg[0] as usize,
                    size.preagg[1] as usize,
                ],
                nulls,
            )
        }
        5 => {
            let index = InspectedIndex::open(relid, None)?;
            index.list_extents(call.rows()?)?;
            Ok(0)
        }
        6 => {
            let index = InspectedIndex::open(relid, None)?;
            let dir = index.directory(false)?;
            let (space, shrink_to, shrink_by) = index.space()?;
            let tail = if space.tail_what.is_null() { c"none" } else { unsafe { CStr::from_ptr(space.tail_what) } };
            let mut nulls = [false; 12];
            nulls[8] = space.tail_gen == 0;
            call.record(
                [
                    dir.nblocks as usize,
                    dir.high_water as usize,
                    space.used as usize,
                    space.reusable as usize,
                    space.pending as usize,
                    space.extents as usize,
                    space.largest as usize,
                    text(tail.to_bytes())?,
                    space.tail_gen as usize,
                    space.tail_end as usize,
                    shrink_to as usize,
                    shrink_by as usize,
                ],
                nulls,
            )
        }
        7 => {
            let index = InspectedIndex::open(relid, None)?;
            let dir = index.directory(false)?;
            let open = dir.blocked_code == i64::from(SIFT_SHRINK_OPEN);
            call.record([text(dir.blocked_by().to_bytes())?, dir.last_shrink as usize], [open, dir.last_shrink == 0])
        }
        8 => {
            let index = InspectedIndex::open(relid, Some(c"segments"))?;
            let rows = call.rows()?;
            index.list_segments(&index.directory(false)?, rows)?;
            Ok(0)
        }
        9 => {
            let index = InspectedIndex::open(relid, None)?;
            let rows = call.rows()?;
            index.list_leaves(&index.directory(false)?, rows)?;
            Ok(0)
        }
        _ => Ok(0),
    }
}
pub(crate) fn col_stats_impl(index: &HostRel, st: &mut SiftIndexStatsC) -> Result<(), SiftError> {
    let dc = dir_read(index, false)?;
    let mcxt = unsafe { sift_cpg_mcxt_current() };
    unsafe { sift_rs_maint_stats_scan(index, sift_pg_base::pg::context(mcxt), dc.segments(), st) }
}
pub(crate) fn roots_verify_impl(index: *mut HostRel, heap: *mut HostRel) -> Result<(), SiftError> {
    unsafe {
        let dc = dir_read(&*index, false)?;
        if dc.recovery {
            sift_cpg_dir_free(dc.snapshot);
            return Ok(());
        }
        let mut gens: Vec<u64> = Vec::new();
        let mut nd = 0u64;
        for e in dc.segments() {
            if e.kind == SIFT_SEG_IMMUTABLE && (e.flags & SIFT_SEG_ROOTS) == 0 {
                gens.push(e.seg_gen);
                nd += e.ndocs;
            }
        }
        sift_cpg_dir_free(dc.snapshot);
        if gens.is_empty() {
            return Ok(());
        }
        crate::maint::maintenance_dispatch::roots_check_commit(&*index, &*heap, &mut gens, nd)
    }
}
#[repr(C)]
pub(crate) struct PromotePrepC {
    pub cx: *mut HostMemCtx,
    pub old_cx: *mut HostMemCtx,
    pub wt: *mut c_void,
    pub st: *mut SiftCWbufStreamC,
    pub schema: *const SiftColSchema,
    pub policy: *const c_void,
    pub pagg: *mut SiftCPaggSpecC,
    pub fill: *mut c_void,
    pub s_flags: u16,
    pub is_index: bool,
    pub key_cut: bool,
    pub cut: *const c_int,
    pub ncut: c_int,
    pub unit_floor: u32,
    pub aim: u32,
    pub budget: usize,
    pub ba: *mut SiftColBatchC,
    pub neu0: *mut SiftSegEntry,
    pub nb: c_int,
    pub fmt: c_int,
    pub ctx_state: *mut c_void,
}
sift_pg_base::from_zeros!(PromotePrepC);
pub(crate) fn promote_next_impl(index: &HostRel) -> Result<c_int, SiftError> {
    unsafe {
        let dc = dir_read(index, true)?;
        let snap = dc.snapshot;
        let mut sealed_idx: Option<usize> = None;
        let mut imm: Vec<SiftSegEntry> = Vec::new();
        let mut xpend: Vec<usize> = Vec::new();
        for (i, &e) in dc.segments().iter().enumerate() {
            if e.kind == SIFT_SEG_IMMUTABLE {
                imm.push(e);
                if (e.flags & SIFT_SEG_XPENDING) != 0 {
                    xpend.push(i);
                }
            } else if e.kind == SIFT_SEG_WBUF_SEALED && sealed_idx.is_none() {
                sealed_idx = Some(i);
            }
        }
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ptr::null_mut());
        let mut p = <PromotePrepC as sift_pg_base::zero::FromZeros>::new_zeroed();
        let prep_res = worker::prepare_promotion(index, snap.cast(), &xpend, sealed_idx, &mut p);
        if prep_res.is_err() || sealed_idx.is_none() {
            sift_cpg_dir_free(snap);
            prep_res?;
            return Ok(SIFT_STEP_IDLE);
        }
        let mut rows = 0u64;
        let mut fmt = p.fmt;
        let mut idx_rows = 0u64;
        let write_res = (|| -> Result<(), SiftError> {
            if p.nb > 0 {
                let (r_out, f_out, ir_out) = promote_write_impl(index, &p, &imm)?;
                rows = r_out;
                fmt = f_out;
                idx_rows = ir_out;
                worker::finish_write(p.ctx_state.cast(), fmt, idx_rows)?;
            }
            Ok(())
        })();
        let commit_res = worker::commit_promotion(p.ctx_state.cast(), rows, write_res.is_ok());
        drop(_mcxt);
        sift_cpg_dir_free(snap);
        let _ = host_mcxt_delete(p.cx);
        write_res?;
        commit_res?;
        Ok(SIFT_STEP_DONE)
    }
}
fn promote_write_impl(index: &HostRel, p: &PromotePrepC, imm: &[SiftSegEntry]) -> Result<(u64, c_int, u64), SiftError> {
    let index = index.as_ptr();
    unsafe {
        use crate::consts::SIFT_COL_FORMAT_TAGS;
        let mut fmt = sift_col_format_minor.load(Ordering::Relaxed);
        let nbr = sift_cwbuf_stream_rows(&*p.st);
        let nb = sift_cwbuf_stream_batches(&*p.st);
        if !sift_cwbuf_stream_kinds_exact(&*p.st) {
            fmt = fmt.min(SIFT_COL_FORMAT_TAGS);
        }
        let w = begin_colw_with_fill(
            &*index,
            p.wt,
            p.schema,
            p.policy,
            fmt,
            sift_pg_base::pg::context(p.cx),
            p.budget,
            p.fill,
        )?;
        let (mut idx_rows, mut largest) = (nbr, 0u64);
        for e in imm {
            idx_rows += e.ndocs;
            largest = largest.max(e.ndocs);
        }
        sift_colw_set_index_rows(w, idx_rows);
        if p.is_index {
            sift_pg_base::host_result!(sift_cpg_mnt_pagg_rewrite_cb(
                &*index,
                imm.as_ptr(),
                imm.len() as c_int,
                p.pagg
            ))?;
        }
        (*p.pagg).lean = p.is_index && sift_cpg_mnt_is_ov_cb(nbr, largest);
        let ovr = sift_rs_maint_overlay_rows(
            opt_slice(imm.as_ptr(), (imm.len() as c_int).max(0) as usize),
            imm.len() as c_int,
            &[],
            0,
        );
        sift_rs_maint_set_unordered(&mut *p.pagg, &*p.schema, nbr + ovr, idx_rows);
        sift_rs_colw_set_preagg(w, p.pagg)?;
        let use_floor = !p.key_cut && sift_rs_maint_unit_floor_applies(p.unit_floor, nbr, nb.max(0) as u64);
        if p.key_cut || use_floor {
            let (c_ptr, c_n, u_rows) =
                if p.key_cut { (p.cut, p.ncut, sift_colk_unit_rows(p.aim)) } else { (ptr::null(), 0, p.unit_floor) };
            sift_rs_colw_set_keyed(w, p.aim, c_ptr, c_n)?;
            let mut bs = ptr::null_mut();
            sift_rs_cwbuf_stream_collect(&mut *p.st, sift_pg_base::pg::context(p.cx), &mut bs)?;
            sift_pg_base::guard::result_out(0i32, |output| {
                sift_rs_colk_write(w, bs, nb, p.schema, c_ptr, c_n, u_rows, McxtRef::from_raw(p.cx), 0, output)
            })?;
        } else {
            loop {
                let got =
                    sift_pg_base::guard::result_out(false, |output| sift_rs_cwbuf_stream_next(p.st, p.ba, output))?;
                if !got {
                    break;
                }
                sift_rs_colw_add(w, p.ba)?;
            }
        }
        let rows = sift_colw_rows(&*w);
        sift_rs_colw_finish(w, p.neu0)?;
        (*p.neu0).flags |= p.s_flags & SIFT_SEG_ROOTS;
        Ok((rows, fmt, idx_rows))
    }
}
pub(crate) fn build_merge_impl(index: &HostRel, gap: u32, gapn: u32, workers: c_int) -> Result<(), SiftError> {
    let res = unsafe { sift_pg_base::pg::pg_try_call(|| worker::build_merge(&*index.as_ptr(), gap, gapn, workers)) }
        .flatten();
    maint_merge_workers.store(0, Ordering::Relaxed);
    maint_after_build.store(false, Ordering::Relaxed);
    res
}
pub(crate) fn track_step_impl(index: &HostRel) -> Result<c_int, SiftError> {
    unsafe { worker::track_step(index) }
}
pub(crate) fn worker_main_impl(main_arg: usize, kind: c_int) -> Result<(), SiftError> {
    unsafe { worker::run_worker(main_arg, kind) }
}
pub(crate) fn worker_step_impl(indexoid: u32, last: bool) -> Result<c_int, SiftError> {
    let r = unsafe {
        crate::maint::worker_dispatch::worker_step_tx(indexoid, last, WORKER_WORKED.load(Ordering::Relaxed))?
    };
    if r == SIFT_STEP_DONE {
        WORKER_WORKED.store(true, Ordering::Relaxed);
    } else if r == SIFT_STEP_FAILED {
        for cut in [false, true] {
            let freed = unsafe { crate::maint::worker_dispatch::worker_fail_sweep(indexoid, cut)? };
            if !cut && freed <= 0 {
                break;
            }
        }
    }
    let _ = (CString::default, sift_cpg_pfree);
    Ok(r)
}
