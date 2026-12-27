//! Rust orchestration for Format 1 global-order walk wrapper, `order_scan_rows`,
//! `order_topn_open` / `topn_*`, `head_sink`, and `order_walk_rows` (demolished from
//! `src/host_pg/f1_pg_eng_gorder.c`).

use crate::leaf::helpers::create_context;
use crate::pg::mcxt::host_mcxt_delete;
use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;

use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::col::pg_prim::{sift_cpg_mcxt_current, sift_cpg_mcxt_switch};
use crate::engine::gorder::{GWalkHostCbs, GWalkRunSpec, GWalkWinnersOut, sift_rs_f1_gwalk_run};
use crate::ffi_guard;
use crate::guard::host_try;

use crate::engine::pg_gorder_op;

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_gwalk_exec(
    cx: *mut HostMemCtx,
    sh: *const c_void,
    heap: *mut HostRel,
    index: *mut HostRel,
    snap: *mut c_void,
    keep: *mut c_void,
    w_out: *mut GWalkWinnersOut,
    out_ok: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        let old = unsafe { sift_cpg_mcxt_switch(cx) };
        let res = (|| -> Result<bool, SiftError> {
            let mut spec: GWalkRunSpec = unsafe { MaybeUninit::zeroed().assume_init() };
            let mut c = pg_gorder_op::BeginWalk {
                arg0: sh.cast_mut().cast(),
                arg1: heap.cast(),
                arg2: index.cast(),
                arg3: snap.cast(),
                arg4: keep.cast(),
                arg5: (&raw mut spec).cast(),
                ..Default::default()
            };
            unsafe { c.execute() }?;
            if !c.flag0 {
                return Ok(false);
            }
            let host = c.arg0;
            let cbs = c.arg1.cast::<GWalkHostCbs>();
            let reader = c.arg2;
            let mut answered = false;
            let run_r = unsafe { sift_rs_f1_gwalk_run(&spec, host, cbs, w_out, &mut answered) };
            let mut ec = pg_gorder_op::EndWalk {
                arg0: host,
                arg1: reader,
                flag0: keep.is_null(),
            };
            let end_r = unsafe { ec.execute() };
            run_r.and(end_r)?;
            Ok(answered)
        })();
        unsafe { sift_cpg_mcxt_switch(old) };
        let ok = res?;
        unsafe { *out_ok = ok };
        Ok(())
    })
}

/// Rust orchestration for `order_scan_rows` (`f1_order_ops.scan_rows`).
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_f1_order_scan_rows(
    spec: *const c_void,
    rows: *mut c_void,
    totals: *mut c_void,
    star: *mut c_void,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut c_void,
    nkeys: c_int,
    quals: *const c_void,
    snap: *mut c_void,
    stats: *mut c_void,
    next_chunk: *const c_void,
    chunk_arg: *mut c_void,
    keep: *mut c_void,
) -> Result<(), SiftError> {
    let mut answered = false;
    let caller = unsafe { sift_cpg_mcxt_current() };
    let mut try_gord = pg_gorder_op::OrderKeys {
        arg0: spec.cast_mut().cast(),
        arg1: index.cast(),
        arg2: keys.cast(),
        number0: i64::from(nkeys),
        flag0: totals.is_null() && star.is_null() && next_chunk.is_null(),
        ..Default::default()
    };
    unsafe { try_gord.execute() }?;
    if try_gord.flag1 {
        let cx = unsafe { create_context(caller, c"sift f1 gorder", false) }?;
        let mut w: GWalkWinnersOut = unsafe { MaybeUninit::zeroed().assume_init() };
        let r = (|| -> Result<(), SiftError> {
            let mut pc = pg_gorder_op::PrepareRows {
                arg0: cx.cast(),
                arg1: spec.cast_mut().cast(),
                arg2: index.cast(),
                arg3: keys.cast(),
                arg4: keep.cast(),
                number0: i64::from(nkeys),
                ..Default::default()
            };
            unsafe { pc.execute() }?;
            let (sh_p, keep_p) = (pc.arg0, pc.arg1);
            host_try(|heb| unsafe {
                sift_rs_f1_gwalk_exec(
                    cx,
                    sh_p,
                    heap,
                    index,
                    snap,
                    keep_p,
                    &mut w,
                    &mut answered,
                    heb,
                )
            })?;
            let mut ec = pg_gorder_op::ReleaseRows {
                arg0: rows.cast(),
                arg1: stats.cast(),
                arg2: (&raw mut w).cast(),
                arg3: spec.cast_mut().cast(),
                flag0: answered,
                ..Default::default()
            };
            unsafe { ec.execute() }
        })();
        let dr = unsafe { host_mcxt_delete(cx) };
        r.and(dr)?;
    }
    if !answered {
        let cx = unsafe { create_context(caller, c"sift f1 rows", false) }?;
        let r = (|| -> Result<(), SiftError> {
            let mut fc = pg_gorder_op::FinishOrder {
                arg0: cx.cast(),
                arg1: spec.cast_mut().cast(),
                arg2: rows.cast(),
                arg3: totals.cast(),
                arg4: star.cast(),
                arg5: heap.cast(),
                value0: index as usize as u64,
                value1: keys as usize as u64,
                value2: quals as usize as u64,
                value3: snap as usize as u64,
                value4: stats as usize as u64,
                value5: next_chunk as usize as u64,
                number0: i64::from(nkeys),
                number1: chunk_arg as usize as i64,
                ..Default::default()
            };
            unsafe { fc.execute() }
        })();
        let dr = unsafe { host_mcxt_delete(cx) };
        r.and(dr)?;
    }
    Ok(())
}
