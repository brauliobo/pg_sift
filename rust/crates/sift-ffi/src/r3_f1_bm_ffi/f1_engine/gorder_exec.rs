//! Rust orchestration for Format 1 global-order walk wrapper, `order_scan_rows`,
//! `order_topn_open` / `topn_*`, `head_sink`, and `order_walk_rows` (demolished from
//! `src/host_pg/f1_pg_eng_gorder.c`).

use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::ffi_guard;
use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::{
    CpgCall, cpg_call, sift_cpg_mcxt_create, sift_cpg_mcxt_current, sift_cpg_mcxt_switch,
    sift_host_pg_mcxt_delete,
};
use crate::r3_f1_bm_ffi::f1_engine::gorder::{
    GWalkHostCbs, GWalkRunSpec, GWalkWinnersOut, sift_rs_f1_gwalk_run,
};

unsafe extern "C" {
    fn sift_cpg_gord_op(op: c_int, c: *mut CpgCall, eb: *mut SiftErrBuf) -> SiftStatus;
}

/// Runs `sift_f1_gwalk`: prepares PG AST/slots via `sift_cpg_gord_op(1)`, runs
/// `sift_rs_f1_gwalk_run` directly in Rust, and releases PG resources via `op 2`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_gwalk_exec(
    cx: *mut HostMemCtx,
    sh: *const c_void,
    heap: *mut c_void,
    index: *mut c_void,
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
            let mut c = CpgCall::default();
            c.p[0] = sh.cast_mut();
            c.p[1] = heap;
            c.p[2] = index;
            c.p[3] = snap;
            c.p[4] = keep;
            c.p[5] = (&raw mut spec).cast();
            cpg_call(sift_cpg_gord_op, 1, &mut c)?;
            if !c.b[0] {
                return Ok(false);
            }
            let host = c.p[0];
            let cbs = c.p[1].cast::<GWalkHostCbs>();
            let reader = c.p[2];
            let mut answered = false;
            let run_r = host_try(|heb| unsafe {
                sift_rs_f1_gwalk_run(&spec, host, cbs, w_out, &mut answered, heb)
            });
            let mut ec = CpgCall::default();
            ec.p[0] = host;
            ec.p[1] = reader;
            ec.b[0] = keep.is_null();
            let end_r = cpg_call(sift_cpg_gord_op, 2, &mut ec);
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
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_order_scan_rows(
    spec: *const c_void,
    rows: *mut c_void,
    totals: *mut c_void,
    star: *mut c_void,
    heap: *mut c_void,
    index: *mut c_void,
    keys: *mut c_void,
    nkeys: c_int,
    quals: *const c_void,
    snap: *mut c_void,
    stats: *mut c_void,
    next_chunk: *const c_void,
    chunk_arg: *mut c_void,
    keep: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        let mut answered = false;
        let caller = unsafe { sift_cpg_mcxt_current() };
        let mut try_gord = CpgCall::default();
        try_gord.p[0] = spec.cast_mut();
        try_gord.p[1] = index;
        try_gord.p[2] = keys;
        try_gord.i[0] = i64::from(nkeys);
        try_gord.b[0] = totals.is_null() && star.is_null() && next_chunk.is_null();
        cpg_call(sift_cpg_gord_op, 3, &mut try_gord)?;
        if try_gord.b[1] {
            let mut cx = ptr::null_mut();
            host_try(|heb| unsafe {
                sift_cpg_mcxt_create(caller, c"sift f1 gorder".as_ptr(), false, &mut cx, heb)
            })?;
            let mut w: GWalkWinnersOut = unsafe { MaybeUninit::zeroed().assume_init() };
            let r = (|| -> Result<(), SiftError> {
                let mut pc = CpgCall::default();
                pc.p[0] = cx.cast();
                pc.p[1] = spec.cast_mut();
                pc.p[2] = index;
                pc.p[3] = keys;
                pc.p[4] = keep;
                pc.i[0] = i64::from(nkeys);
                cpg_call(sift_cpg_gord_op, 4, &mut pc)?;
                let (sh_p, keep_p) = (pc.p[0], pc.p[1]);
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
                let mut ec = CpgCall::default();
                ec.p[0] = rows;
                ec.p[1] = stats;
                ec.p[2] = (&raw mut w).cast();
                ec.p[3] = spec.cast_mut();
                ec.b[0] = answered;
                cpg_call(sift_cpg_gord_op, 5, &mut ec)
            })();
            let dr = host_try(|heb| unsafe { sift_host_pg_mcxt_delete(cx, heb) });
            r.and(dr)?;
        }
        if !answered {
            let mut cx = ptr::null_mut();
            host_try(|heb| unsafe {
                sift_cpg_mcxt_create(caller, c"sift f1 rows".as_ptr(), false, &mut cx, heb)
            })?;
            let r = (|| -> Result<(), SiftError> {
                let mut fc = CpgCall::default();
                fc.p[0] = cx.cast();
                fc.p[1] = spec.cast_mut();
                fc.p[2] = rows;
                fc.p[3] = totals;
                fc.p[4] = star;
                fc.p[5] = heap;
                fc.u[0] = index as usize as u64;
                fc.u[1] = keys as usize as u64;
                fc.u[2] = quals as usize as u64;
                fc.u[3] = snap as usize as u64;
                fc.u[4] = stats as usize as u64;
                fc.u[5] = next_chunk as usize as u64;
                fc.i[0] = i64::from(nkeys);
                fc.i[1] = chunk_arg as usize as i64;
                cpg_call(sift_cpg_gord_op, 6, &mut fc)
            })();
            let dr = host_try(|heb| unsafe { sift_host_pg_mcxt_delete(cx, heb) });
            r.and(dr)?;
        }
        Ok(())
    })
}
