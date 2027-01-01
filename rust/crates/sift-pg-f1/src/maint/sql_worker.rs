use super::maintenance_hooks::PromoteState;
use crate::abi::bm::SIFT_SEG_IMMUTABLE;
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::sift_cpg_mcxt_current;
use crate::col::pg_prim::text_datum_bytes;
use crate::core::order_bound::sift_colk_unit_rows;
use crate::maint::inspect_orch::{SiftIndexStatsC, sift_rs_maint_stats_scan};
use crate::maint::merge::orch::{begin_colw_with_fill, sift_rs_maint_set_unordered};
use crate::maint::ops::{sift_cpg_mnt_is_ov_cb, sift_cpg_mnt_pagg_rewrite_cb};
use crate::maint::{
    maint_after_build, maint_merge_workers, sift_rs_maint_overlay_rows, sift_rs_maint_reindex_wanted,
    sift_rs_maint_unit_floor_applies,
};
use crate::order::sift_rs_colk_write;
use crate::root::am::sift_col_format_minor;
use crate::seg_write::finish::sift_rs_colw_finish;
use crate::seg_write::types::{sift_colw_rows, sift_colw_set_index_rows};
use crate::seg_write::{sift_rs_colw_add, sift_rs_colw_set_keyed, sift_rs_colw_set_preagg};
use crate::wbuf::SIFT_SEG_WBUF_SEALED;
use crate::wbuf::stream::{
    sift_cwbuf_stream_batches, sift_cwbuf_stream_kinds_exact, sift_cwbuf_stream_rows, sift_rs_cwbuf_stream_collect,
    sift_rs_cwbuf_stream_next,
};
use core::ffi::c_int;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::{HostCallInfo, HostRel};
use sift_host::SiftError;
use sift_pg_base::pg::{PgMcxtGuard, PgMemCtx};
static WORKER_WORKED: AtomicBool = AtomicBool::new(false);
use crate::abi::consts::{SIFT_DIR_POLICY_MAX, SIFT_STEP_DONE};
use crate::abi::consts_shared::SIFT_SHRINK_OPEN;
use crate::bm25::pg_b::maint::SIFT_STEP_FAILED;
use crate::consts::{SIFT_SEG_ROOTS, SIFT_SEG_XPENDING, SIFT_STEP_IDLE};
fn text(value: &[u8]) -> Result<usize, SiftError> {
    text_datum_bytes(value)
}
use super::worker_dispatch as worker;
use worker::{IndexCall, InspectedIndex};
fn dir_read(index: &HostRel, col_dir: bool) -> Result<worker::WorkerDirectory, SiftError> {
    worker::read_directory(index, col_dir)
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
        && sift_rs_maint_reindex_wanted(Some(why))
    {
        let (why, name) = (why.to_string_lossy(), status.name.to_string_lossy());
        blockers.push(text(format!("REINDEX recommended ({why}): the server does not rewrite an index by itself, REINDEX INDEX CONCURRENTLY {name} does").as_bytes())?);
    }
    let (first, count) = (blockers.as_ptr(), blockers.len() as i64);
    let array = unsafe { crate::leaf::pg::construct_array(first.cast(), count) }?;
    Ok(array as usize)
}
pub(crate) fn maint_sql_impl(which: c_int, fcinfo: &HostCallInfo) -> Result<usize, SiftError> {
    let call = IndexCall::new(fcinfo);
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
            let tail = space.tail_what.as_deref().unwrap_or(c"none");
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
    unsafe { sift_rs_maint_stats_scan(index, &*mcxt, dc.segments(), st) }
}
pub(crate) fn roots_verify_impl(index: &HostRel, heap: &HostRel) -> Result<(), SiftError> {
    let dc = dir_read(index, false)?;
    if dc.recovery {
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
    if gens.is_empty() {
        return Ok(());
    }
    crate::maint::maintenance_dispatch::roots_check_commit(index, heap, &mut gens, nd)
}
pub(crate) fn promote_next_impl(index: &HostRel) -> Result<c_int, SiftError> {
    unsafe {
        let dc = crate::seg::core_exports::column_directory(index, false, false)?;
        let mut sealed_idx: Option<usize> = None;
        let mut imm: Vec<SiftSegEntry> = Vec::new();
        let mut xpend: Vec<usize> = Vec::new();
        for (i, &e) in dc.columns().iter().enumerate() {
            if e.kind == SIFT_SEG_IMMUTABLE {
                imm.push(e);
                if (e.flags & SIFT_SEG_XPENDING) != 0 {
                    xpend.push(i);
                }
            } else if e.kind == SIFT_SEG_WBUF_SEALED && sealed_idx.is_none() {
                sealed_idx = Some(i);
            }
        }
        worker::settle_pending(index, dc.columns(), &xpend)?;
        let Some(idx) = sealed_idx else { return Ok(SIFT_STEP_IDLE) };
        let cx = PgMemCtx::small(sift_pg_base::pg::context(sift_cpg_mcxt_current()), c"sift_col promote")?;
        let _current = PgMcxtGuard::switch(cx.mcxt().as_ptr());
        let mut p = worker::prepare_promotion(index, &dc.columns()[idx], cx.mcxt())?;
        let mut rows = 0;
        let write_res = (|| -> Result<(), SiftError> {
            if p.nb > 0 {
                let (count, fmt, idx_rows) = promote_write_impl(index, &mut p, &imm)?;
                rows = count;
                worker::finish_write(&mut p, fmt, idx_rows)?;
            }
            Ok(())
        })();
        let commit_res = worker::commit_promotion(p, rows, write_res.is_ok());
        write_res?;
        commit_res?;
        Ok(SIFT_STEP_DONE)
    }
}
fn promote_write_impl(
    index: &HostRel,
    p: &mut PromoteState<'_>,
    imm: &[SiftSegEntry],
) -> Result<(u64, c_int, u64), SiftError> {
    unsafe {
        use crate::consts::SIFT_COL_FORMAT_TAGS;
        let mut fmt = sift_col_format_minor.load(Ordering::Relaxed);
        let nbr = sift_cwbuf_stream_rows(&*p.st);
        let nb = sift_cwbuf_stream_batches(&*p.st);
        if !sift_cwbuf_stream_kinds_exact(&*p.st) {
            fmt = fmt.min(SIFT_COL_FORMAT_TAGS);
        }
        let w = begin_colw_with_fill(&*index, p.wt, &*p.schema, p.policy, fmt, &*p.cx, p.budget, p.fill)?;
        let (mut idx_rows, mut largest) = (nbr, 0u64);
        for e in imm {
            idx_rows += e.ndocs;
            largest = largest.max(e.ndocs);
        }
        sift_colw_set_index_rows(w, idx_rows);
        if p.is_index {
            sift_pg_base::host_result!(sift_cpg_mnt_pagg_rewrite_cb(&*index, imm, &mut p.rw))?;
        }
        p.rw.lean = p.is_index && sift_cpg_mnt_is_ov_cb(nbr, largest);
        let ovr = sift_rs_maint_overlay_rows(imm, imm.len() as c_int, &[], 0);
        sift_rs_maint_set_unordered(&mut p.rw, &*p.schema, nbr + ovr, idx_rows);
        sift_rs_colw_set_preagg(w, &p.rw)?;
        let use_floor = p.cut.is_none() && sift_rs_maint_unit_floor_applies(p.unit_floor, nbr, nb.max(0) as u64);
        if p.cut.is_some() || use_floor {
            let cut = p.cut.unwrap_or_default();
            let u_rows = if p.cut.is_some() { sift_colk_unit_rows(p.aim) } else { p.unit_floor };
            sift_rs_colw_set_keyed(w, p.aim, cut)?;
            let bs = sift_rs_cwbuf_stream_collect(&mut *p.st, &*p.cx)?;
            sift_rs_colk_write(&mut *w, bs.into_iter(), &*p.schema, cut, u_rows, p.cx, 0)?;
        } else {
            loop {
                if !sift_rs_cwbuf_stream_next(&mut *p.st, &mut *p.ba)? {
                    break;
                }
                sift_rs_colw_add(w, &*p.ba)?;
            }
        }
        let rows = sift_colw_rows(&*w);
        sift_rs_colw_finish(w, &mut p.neu[0])?;
        p.neu[0].flags |= p.s.flags & SIFT_SEG_ROOTS;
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
    worker::track_step(index)
}
pub(crate) fn worker_main_impl(main_arg: usize, kind: c_int) -> Result<(), SiftError> {
    worker::run_worker(main_arg, kind)
}
pub(crate) fn worker_step_impl(indexoid: u32, last: bool) -> Result<c_int, SiftError> {
    let r = crate::maint::worker_dispatch::worker_step_tx(indexoid, last, WORKER_WORKED.load(Ordering::Relaxed))?;
    if r == SIFT_STEP_DONE {
        WORKER_WORKED.store(true, Ordering::Relaxed);
    } else if r == SIFT_STEP_FAILED {
        for cut in [false, true] {
            let freed = crate::maint::worker_dispatch::worker_fail_sweep(indexoid, cut)?;
            if !cut && freed <= 0 {
                break;
            }
        }
    }
    Ok(r)
}
