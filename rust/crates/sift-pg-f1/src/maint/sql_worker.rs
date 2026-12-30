use crate::abi::bm::SIFT_SEG_IMMUTABLE;
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::{
    sift_cpg_arg_bool, sift_cpg_arg_oid, sift_cpg_cstr_to_text, sift_cpg_mcxt_current,
    sift_cpg_pfree, sift_cpg_srf_init, sift_cpg_tuple_form_datum,
};
use crate::common::host_out;
use crate::core::SiftColBatchC;
use crate::core::order_bound::sift_colk_unit_rows;
use crate::maint::inspect_orch::{
    SiftIndexStatsC, sift_rs_maint_extents_emit, sift_rs_maint_index_info_scan,
    sift_rs_maint_leaves_emit, sift_rs_maint_leaves_scan, sift_rs_maint_repair_scan,
    sift_rs_maint_segments_sql, sift_rs_maint_stats_scan,
};
use crate::maint::merge::orch::{begin_colw_with_fill, sift_rs_maint_set_unordered};
use crate::maint::ops::{
    sift_cpg_mnt_is_ov_cb, sift_cpg_mnt_leaves_unit_cb, sift_cpg_mnt_pagg_rewrite_cb,
    sift_cpg_mnt_repair_gate_cb,
};
use crate::maint::{
    maint_after_build, maint_merge_workers, sift_rs_maint_overlay_rows,
    sift_rs_maint_reindex_wanted, sift_rs_maint_unit_floor_applies,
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
    SiftCWbufStreamC, sift_cwbuf_stream_batches, sift_cwbuf_stream_kinds_exact,
    sift_cwbuf_stream_rows, sift_rs_cwbuf_stream_collect, sift_rs_cwbuf_stream_next,
};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::{HostCallInfo, HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
use std::ffi::CString;
static WORKER_WORKED: AtomicBool = AtomicBool::new(false);
use crate::abi::consts::{SIFT_DIR_POLICY_MAX, SIFT_STEP_DONE};
use crate::abi::consts_shared::SIFT_SHRINK_OPEN;
use crate::bm25::pg_b::maint::SIFT_STEP_FAILED;
use crate::consts::{SIFT_SEG_ROOTS, SIFT_SEG_XPENDING, SIFT_STEP_IDLE};
#[inline]
fn cstr_datum(s: *const c_char) -> Result<usize, SiftError> {
    unsafe {
        let bytes = if s.is_null() {
            b"" as &[u8]
        } else {
            CStr::from_ptr(s).to_bytes()
        };
        host_out(0, |output, err| {
            sift_cpg_cstr_to_text(bytes.as_ptr().cast(), bytes.len() as c_int, output, err)
        })
    }
}
#[inline]
fn str_datum(s: &str) -> Result<usize, SiftError> {
    host_out(0, |output, err| unsafe {
        sift_cpg_cstr_to_text(s.as_ptr().cast(), s.len() as c_int, output, err)
    })
}
#[inline]
fn form_row(fcinfo: *mut HostCallInfo, vals: &[usize], nulls: &[bool]) -> Result<usize, SiftError> {
    host_out(0, |output, err| unsafe {
        sift_cpg_tuple_form_datum(fcinfo, vals.as_ptr(), nulls.as_ptr(), output, err)
    })
}
use super::worker_dispatch as worker;
use crate::col::pg_prim::sift_cpg_dir_free;
fn init_srf(fcinfo: *mut HostCallInfo) -> Result<*mut sift_abi::handles::ReturnSetInfo, SiftError> {
    host_out(ptr::null_mut(), |output, err| unsafe {
        sift_cpg_srf_init(fcinfo, output, err)
    })
}
fn open_inspect(relid: u32, usage: *const c_char) -> Result<*mut HostRel, SiftError> {
    host_out(ptr::null_mut(), |out, err| unsafe {
        worker::open_inspect(relid, usage, out, err)
    })
}
fn dir_read(index: *mut HostRel, col_dir: bool) -> Result<worker::Directory, SiftError> {
    host_out(worker::Directory::default(), |out, err| unsafe {
        worker::read_directory(index, col_dir, out, err)
    })
}
pub(crate) fn maint_sql_impl(which: c_int, fcinfo: *mut HostCallInfo) -> Result<usize, SiftError> {
    unsafe {
        let relid = sift_cpg_arg_oid(fcinfo, 0);
        match which {
            0 => {
                let index = open_inspect(relid, ptr::null())?;
                let res = crate::maint::worker_dispatch::sql_status_aux(index, true);
                worker::close_inspection(index);
                let why = res?.why;
                if why.is_null() {
                    crate::leaf::pg::isnull(fcinfo);
                    Ok(0)
                } else {
                    cstr_datum(why)
                }
            }
            1 => {
                let index = open_inspect(relid, ptr::null())?;
                let res = (|| -> Result<usize, SiftError> {
                    let s = crate::maint::worker_dispatch::sql_status_aux(index, false)?;
                    let mut bl: Vec<usize> = Vec::with_capacity(4);
                    if !s.async_on {
                        bl.push(str_datum("sift.async_maintenance is off")?);
                    }
                    if s.recovery {
                        bl.push(str_datum("standby")?);
                    }
                    if s.is_temp {
                        bl.push(str_datum("temporary table")?);
                    }
                    if !s.why.is_null() && sift_rs_maint_reindex_wanted(s.why) {
                        let ws = CStr::from_ptr(s.why).to_string_lossy();
                        let rs = if s.idx_ref.is_null() {
                            String::new()
                        } else {
                            CStr::from_ptr(s.idx_ref).to_string_lossy().into_owned()
                        };
                        bl.push(str_datum(&format!(
                            "REINDEX recommended ({ws}): the server does not rewrite an index by itself, REINDEX INDEX CONCURRENTLY {rs} does"
                        ))?);
                    }
                    let arr = crate::leaf::pg::run(|eb| {
                        crate::leaf::pg::raw::construct_array(
                            bl.as_ptr().cast_mut().cast(),
                            bl.len() as i64,
                            eb,
                        )
                    })?;
                    let vals: [usize; 7] = [
                        s.heap_oid as usize,
                        s.last_vac as usize,
                        s.ch as usize,
                        s.th as usize,
                        if s.why.is_null() {
                            0
                        } else {
                            cstr_datum(s.why)?
                        },
                        s.maint_req_at as usize,
                        arr as usize,
                    ];
                    let nulls: [bool; 7] = [
                        false,
                        !s.has_ch || s.last_vac == 0,
                        !s.has_ch,
                        !s.has_ch,
                        s.why.is_null(),
                        s.maint_req_at == 0,
                        false,
                    ];
                    form_row(fcinfo, &vals, &nulls)
                })();
                worker::close_inspection(index);
                res
            }
            2 => Ok(usize::from(
                crate::maint::worker_dispatch::sql_maintain_run(relid)?,
            )),
            3 => {
                let dry = sift_cpg_arg_bool(fcinfo, 1);
                let mut rsi = ptr::null_mut();
                let index = crate::maint::worker_dispatch::sql_repair_lock(relid)?;
                let res = (|| -> Result<(), SiftError> {
                    host_result!(sift_cpg_srf_init(fcinfo, &mut rsi))?;
                    let dc = dir_read(index, false)?;
                    let mcxt = sift_cpg_mcxt_current();
                    sift_rs_maint_repair_scan(
                        index,
                        mcxt,
                        opt_slice(dc.segments, dc.nsegs.max(0) as usize),
                        dry,
                        sift_cpg_mnt_repair_gate_cb,
                        rsi.cast(),
                    )
                })();
                let _ = crate::maint::worker_dispatch::sql_repair_unlock(index);
                res?;
                Ok(0)
            }
            4 => {
                let index = open_inspect(relid, c"index_info".as_ptr())?;
                let res = (|| -> Result<usize, SiftError> {
                    let dc = dir_read(index, true)?;
                    let (segs, nsegs, nblocks, high_water) =
                        (dc.segments, dc.nsegs, dc.nblocks, dc.high_water);
                    let ic = crate::maint::worker_dispatch::sql_info_aux_begin(index, nsegs)?;
                    let (mut rows, mut bytes, mut units, mut pb, mut pu) =
                        (0i64, 0i64, 0i64, 0i64, 0i64);
                    let mut nwbuf: c_int = 0;
                    let mcxt = sift_cpg_mcxt_current();
                    sift_rs_maint_index_info_scan(
                        index,
                        mcxt,
                        opt_slice(segs, nsegs.max(0) as usize),
                        ic.plain_segs,
                        ic.nplain_ptr,
                        &mut rows,
                        &mut bytes,
                        &mut units,
                        &mut pb,
                        &mut pu,
                        &mut nwbuf,
                    )?;
                    units += crate::maint::worker_dispatch::sql_info_aux_end(ic.plain);
                    let vals: [usize; 16] = [
                        nblocks as usize,
                        high_water as usize,
                        ic.fs_blocks as usize,
                        ic.fs_reusable as usize,
                        ic.fs_records as usize,
                        nsegs as usize,
                        SIFT_DIR_POLICY_MAX as usize,
                        rows as usize,
                        bytes as usize,
                        units as usize,
                        nwbuf as usize,
                        ic.ncols as usize,
                        usize::from(!ic.rec && ic.busy),
                        cstr_datum(ic.simd_name)?,
                        pb as usize,
                        pu as usize,
                    ];
                    let mut nulls = [false; 16];
                    nulls[12] = ic.rec;
                    form_row(fcinfo, &vals, &nulls)
                })();
                worker::close_inspection(index);
                res
            }
            5 => {
                let index = open_inspect(relid, ptr::null())?;
                let res = (|| -> Result<(), SiftError> {
                    let rsi = init_srf(fcinfo)?;
                    let (rows, n) = crate::maint::worker_dispatch::sql_extents(index)?;
                    sift_rs_maint_extents_emit(rsi.cast(), rows, n)
                })();
                worker::close_inspection(index);
                res?;
                Ok(0)
            }
            6 => {
                let index = open_inspect(relid, ptr::null())?;
                let res = (|| -> Result<usize, SiftError> {
                    let dc = dir_read(index, false)?;
                    let (t, to_blk, shrink_rem) = crate::maint::worker_dispatch::sql_space(index)?;
                    let vals: [usize; 12] = [
                        dc.nblocks as usize,
                        dc.high_water as usize,
                        t.used as usize,
                        t.reusable as usize,
                        t.pending as usize,
                        t.extents as usize,
                        t.largest as usize,
                        if t.tail_what.is_null() {
                            str_datum("none")?
                        } else {
                            cstr_datum(t.tail_what)?
                        },
                        t.tail_gen as usize,
                        t.tail_end as usize,
                        to_blk as usize,
                        shrink_rem as usize,
                    ];
                    let mut nulls = [false; 12];
                    nulls[8] = t.tail_gen == 0;
                    form_row(fcinfo, &vals, &nulls)
                })();
                worker::close_inspection(index);
                res
            }
            7 => {
                let index = open_inspect(relid, ptr::null())?;
                let res = (|| -> Result<usize, SiftError> {
                    let dc = dir_read(index, false)?;
                    let (blocked_name, blocked_code) = (dc.blocked_name, dc.blocked_code);
                    let last_shrink = dc.last_shrink;
                    let vals: [usize; 2] = [cstr_datum(blocked_name)?, last_shrink as usize];
                    let nulls: [bool; 2] =
                        [blocked_code == SIFT_SHRINK_OPEN as i64, last_shrink == 0];
                    form_row(fcinfo, &vals, &nulls)
                })();
                worker::close_inspection(index);
                res
            }
            8 => {
                let index = open_inspect(relid, c"segments".as_ptr())?;
                let res = (|| -> Result<(), SiftError> {
                    let rsi = init_srf(fcinfo)?;
                    let dc = dir_read(index, false)?;
                    let mcxt = sift_cpg_mcxt_current();
                    sift_rs_maint_segments_sql(
                        rsi.cast(),
                        index,
                        mcxt,
                        opt_slice(dc.segments, dc.nsegs.max(0) as usize),
                        dc.tomb_segment,
                    )
                })();
                worker::close_inspection(index);
                res?;
                Ok(0)
            }
            9 => {
                let index = open_inspect(relid, ptr::null())?;
                let res = (|| -> Result<(), SiftError> {
                    let rsi = init_srf(fcinfo)?;
                    let dc = dir_read(index, false)?;
                    let (sc, nsegs) = (dc.schema, dc.nsegs);
                    let ncols = dc.ncols.max(1);
                    let mut ch = vec![0i64; ncols * 5];
                    let mut by = vec![0i64; ncols];
                    let mut dn = vec![0i64; ncols];
                    let mut db = vec![0i64; ncols];
                    let mut paths: Vec<*const c_char> = vec![ptr::null(); ncols];
                    let mut types: Vec<*const c_char> = vec![ptr::null(); ncols];
                    let mcxt = sift_cpg_mcxt_current();
                    sift_rs_maint_leaves_scan(
                        index,
                        mcxt,
                        sc,
                        opt_slice(dc.segments, nsegs.max(0) as usize),
                        sift_cpg_mnt_leaves_unit_cb,
                        ch.as_mut_ptr(),
                        by.as_mut_ptr(),
                        dn.as_mut_ptr(),
                        db.as_mut_ptr(),
                    )?;
                    crate::maint::worker_dispatch::sql_leaves_names(
                        index, sc, &mut paths, &mut types,
                    )?;
                    sift_rs_maint_leaves_emit(
                        rsi.cast(),
                        sc,
                        paths.as_ptr(),
                        types.as_ptr(),
                        ch.as_ptr(),
                        by.as_ptr(),
                        db.as_ptr(),
                    )
                })();
                worker::close_inspection(index);
                res?;
                Ok(0)
            }
            _ => Ok(0),
        }
    }
}
pub(crate) fn col_stats_impl(
    index: *mut HostRel,
    st: *mut SiftIndexStatsC,
) -> Result<(), SiftError> {
    let dc = dir_read(index, false)?;
    let mcxt = unsafe { sift_cpg_mcxt_current() };
    unsafe {
        sift_rs_maint_stats_scan(
            index,
            mcxt,
            opt_slice(dc.segments, dc.nsegs.max(0) as usize),
            &mut *st.cast::<SiftIndexStatsC>(),
        )
    }
}
pub(crate) fn roots_verify_impl(index: *mut HostRel, heap: *mut HostRel) -> Result<(), SiftError> {
    unsafe {
        let dc = dir_read(index, false)?;
        if dc.recovery {
            sift_cpg_dir_free(dc.snapshot);
            return Ok(());
        }
        let (segs, nsegs) = (dc.segments, dc.nsegs as usize);
        let mut gens: Vec<u64> = Vec::new();
        let mut nd = 0u64;
        for e in opt_slice(segs, nsegs) {
            if e.kind == SIFT_SEG_IMMUTABLE && (e.flags & SIFT_SEG_ROOTS) == 0 {
                gens.push(e.seg_gen);
                nd += e.ndocs;
            }
        }
        sift_cpg_dir_free(dc.snapshot);
        if gens.is_empty() {
            return Ok(());
        }
        crate::maint::maintenance_dispatch::roots_check_commit(index, heap, &mut gens, nd)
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
pub(crate) fn promote_next_impl(index: *mut HostRel) -> Result<c_int, SiftError> {
    unsafe {
        let dc = dir_read(index, true)?;
        let snap = dc.snapshot;
        let segs = dc.segments;
        let nsegs = dc.nsegs as usize;
        let mut sealed_idx: Option<usize> = None;
        let mut imm: Vec<SiftSegEntry> = Vec::new();
        let mut xpend: Vec<usize> = Vec::new();
        for (i, &e) in opt_slice(segs, nsegs).iter().enumerate() {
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
        let prep_res = host_result!(worker::prepare_promotion(
            index,
            snap.cast(),
            &xpend,
            sealed_idx,
            &mut p
        ));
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
                host_result!(worker::finish_write(p.ctx_state.cast(), fmt, idx_rows))?;
            }
            Ok(())
        })();
        let commit_res = sift_pg_base::host_result!(worker::commit_promotion(
            p.ctx_state.cast(),
            rows,
            write_res.is_ok()
        ));
        drop(_mcxt);
        sift_cpg_dir_free(snap);
        let _ = host_mcxt_delete(p.cx);
        write_res?;
        commit_res?;
        Ok(SIFT_STEP_DONE)
    }
}
fn promote_write_impl(
    index: *mut HostRel,
    p: &PromotePrepC,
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
        let w = begin_colw_with_fill(index, p.wt, p.schema, p.policy, fmt, p.cx, p.budget, p.fill)?;
        let (mut idx_rows, mut largest) = (nbr, 0u64);
        for e in imm {
            idx_rows += e.ndocs;
            largest = largest.max(e.ndocs);
        }
        sift_colw_set_index_rows(w, idx_rows);
        if p.is_index {
            sift_pg_base::host_result!(sift_cpg_mnt_pagg_rewrite_cb(
                index,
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
        let use_floor =
            !p.key_cut && sift_rs_maint_unit_floor_applies(p.unit_floor, nbr, nb.max(0) as u64);
        if p.key_cut || use_floor {
            let (c_ptr, c_n, u_rows) = if p.key_cut {
                (p.cut, p.ncut, sift_colk_unit_rows(p.aim))
            } else {
                (ptr::null(), 0, p.unit_floor)
            };
            sift_rs_colw_set_keyed(w, p.aim, c_ptr, c_n)?;
            let mut bs = ptr::null_mut();
            sift_rs_cwbuf_stream_collect(&mut *p.st, p.cx, &mut bs)?;
            sift_pg_base::guard::result_out(0i32, |output| {
                sift_rs_colk_write(w, bs, nb, p.schema, c_ptr, c_n, u_rows, p.cx, 0, output)
            })?;
        } else {
            loop {
                let got = sift_pg_base::guard::result_out(false, |output| {
                    sift_rs_cwbuf_stream_next(p.st, p.ba, output)
                })?;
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
pub(crate) fn build_merge_impl(
    index: *mut HostRel,
    gap: u32,
    gapn: u32,
    workers: c_int,
) -> Result<(), SiftError> {
    let res = unsafe { host_result!(worker::build_merge(index, gap, gapn, workers)) };
    maint_merge_workers.store(0, Ordering::Relaxed);
    maint_after_build.store(false, Ordering::Relaxed);
    res
}
pub(crate) fn track_step_impl(index: *mut HostRel) -> Result<c_int, SiftError> {
    host_out(0, |out, err| unsafe { worker::track_step(index, out, err) })
}
pub(crate) fn worker_main_impl(main_arg: usize, kind: c_int) -> Result<(), SiftError> {
    unsafe { host_result!(worker::run_worker(main_arg, kind)) }
}
pub(crate) fn worker_step_impl(indexoid: u32, last: bool) -> Result<c_int, SiftError> {
    let r = unsafe {
        crate::maint::worker_dispatch::worker_step_tx(
            indexoid,
            last,
            WORKER_WORKED.load(Ordering::Relaxed),
        )?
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
