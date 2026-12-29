use crate::col::pg_prim::{sift_cpg_mcxt_current, sift_cpg_mcxt_switch};
use crate::engine::gorder::{GWalkRunSpec, GWalkWinnersOut, sift_rs_f1_gwalk_run};
use crate::engine::pg::gorder_op;
use crate::leaf::helpers::create_context;
use crate::pg::mcxt::host_mcxt_delete;
use core::ffi::{c_int, c_void};
use sift_abi::{HostMemCtx, HostRel, HostSnap};
use sift_host::SiftError;
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_f1_gwalk_exec(
    cx: *mut HostMemCtx,
    sh: *const c_void,
    heap: *mut HostRel,
    index: *mut HostRel,
    snap: *mut HostSnap,
    keep: *mut c_void,
    w_out: *mut GWalkWinnersOut,
    out_ok: &mut bool,
) -> Result<(), SiftError> {
    let old = unsafe { sift_cpg_mcxt_switch(cx) };
    let res = (|| -> Result<bool, SiftError> {
        let mut spec = GWalkRunSpec::default();
        let Some((host, cbs, reader)) =
            (unsafe { gorder_op::begin_walk(sh, heap, index, snap, keep, &mut spec)? })
        else {
            return Ok(false);
        };
        let mut answered = false;
        let run_r = unsafe { sift_rs_f1_gwalk_run(&spec, host, cbs, w_out, &mut answered) };
        unsafe { gorder_op::end_walk(host, reader, keep.is_null()) };
        run_r?;
        Ok(answered)
    })();
    unsafe { sift_cpg_mcxt_switch(old) };
    *out_ok = res?;
    Ok(())
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_f1_order_scan_rows(
    spec: *const sift_abi::handles::SiftAggSpec,
    rows: *mut c_void,
    totals: *mut c_void,
    star: *mut c_void,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut c_void,
    nkeys: c_int,
    quals: *const sift_abi::PgList,
    snap: *mut HostSnap,
    stats: *mut sift_abi::handles::SiftAggScanStats,
    next_chunk: *const c_void,
    chunk_arg: *mut c_void,
    keep: *mut c_void,
) -> Result<(), SiftError> {
    let mut answered = false;
    let caller = unsafe { sift_cpg_mcxt_current() };
    let simple = totals.is_null() && star.is_null() && next_chunk.is_null();
    if unsafe { gorder_op::can_use_gorder(spec, index, keys, nkeys, simple) } {
        let cx = unsafe { create_context(caller, c"sift f1 gorder", false) }?;
        let mut w = GWalkWinnersOut::default();
        let r = (|| -> Result<(), SiftError> {
            let (sh_p, keep_p) =
                unsafe { gorder_op::prepare_rows(cx, spec, index, keys, keep, nkeys)? };
            unsafe {
                sift_rs_f1_gwalk_exec(cx, sh_p, heap, index, snap, keep_p, &mut w, &mut answered)?;
                gorder_op::release_rows(rows, stats, &w, spec, answered)
            }
        })();
        let dr = unsafe { host_mcxt_delete(cx) };
        r.and(dr)?;
    }
    if !answered {
        let cx = unsafe { create_context(caller, c"sift f1 rows", false) }?;
        let r = unsafe {
            gorder_op::finish_order(
                cx, spec, rows, totals, star, heap, index, keys, nkeys, quals, snap, stats,
                next_chunk, chunk_arg,
            )
        };
        let dr = unsafe { host_mcxt_delete(cx) };
        r.and(dr)?;
    }
    Ok(())
}
