//! Rust orchestration for Format 1 global-order walk wrapper, `order_scan_rows`,
//! `order_topn_open` / `topn_*`, `head_sink`, and `order_walk_rows` (demolished from
//! `src/host_pg/f1_pg_eng_gorder.c`).

use crate::leaf::helpers::create_context;
use crate::pg::mcxt::host_mcxt_delete;
use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::col::pg_prim::{CpgCall, sift_cpg_mcxt_current, sift_cpg_mcxt_switch};
use crate::engine::gorder::{GWalkHostCbs, GWalkRunSpec, GWalkWinnersOut, sift_rs_f1_gwalk_run};
use crate::ffi_guard;
use crate::guard::host_try;

use crate::engine::pg_gorder_op::gord_op;

/// Runs `sift_f1_gwalk`: prepares PG AST/slots via `gord_op(1)`, runs
/// `sift_rs_f1_gwalk_run` directly in Rust, and releases PG resources via `op 2`.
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
            let mut c = CpgCall::default()
                .p(0, sh.cast_mut())
                .p(1, heap)
                .p(2, index)
                .p(3, snap)
                .p(4, keep)
                .p(5, (&raw mut spec).cast());
            unsafe { gord_op(1, &mut c) }?;
            if !c.b[0] {
                return Ok(false);
            }
            let host = c.p[0];
            let cbs = c.p[1].cast::<GWalkHostCbs>();
            let reader = c.p[2];
            let mut answered = false;
            let run_r = unsafe { sift_rs_f1_gwalk_run(&spec, host, cbs, w_out, &mut answered) };
            let mut ec = CpgCall::default()
                .p(0, host)
                .p(1, reader)
                .b(0, keep.is_null());
            let end_r = unsafe { gord_op(2, &mut ec) };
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
        let mut try_gord = CpgCall::default()
            .p(0, spec.cast_mut())
            .p(1, index)
            .p(2, keys)
            .i(0, i64::from(nkeys))
            .b(
                0,
                totals.is_null() && star.is_null() && next_chunk.is_null(),
            );
        unsafe { gord_op(3, &mut try_gord) }?;
        if try_gord.b[1] {
            let cx = unsafe { create_context(caller, c"sift f1 gorder", false) }?;
            let mut w: GWalkWinnersOut = unsafe { MaybeUninit::zeroed().assume_init() };
            let r = (|| -> Result<(), SiftError> {
                let mut pc = CpgCall::default()
                    .p(0, cx.cast())
                    .p(1, spec.cast_mut())
                    .p(2, index)
                    .p(3, keys)
                    .p(4, keep)
                    .i(0, i64::from(nkeys));
                unsafe { gord_op(4, &mut pc) }?;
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
                let mut ec = CpgCall::default()
                    .p(0, rows)
                    .p(1, stats)
                    .p(2, (&raw mut w).cast())
                    .p(3, spec.cast_mut())
                    .b(0, answered);
                unsafe { gord_op(5, &mut ec) }
            })();
            let dr = unsafe { host_mcxt_delete(cx) };
            r.and(dr)?;
        }
        if !answered {
            let cx = unsafe { create_context(caller, c"sift f1 rows", false) }?;
            let r = (|| -> Result<(), SiftError> {
                let mut fc = CpgCall::default()
                    .p(0, cx.cast())
                    .p(1, spec.cast_mut())
                    .p(2, rows)
                    .p(3, totals)
                    .p(4, star)
                    .p(5, heap)
                    .u(0, index as usize as u64)
                    .u(1, keys as usize as u64)
                    .u(2, quals as usize as u64)
                    .u(3, snap as usize as u64)
                    .u(4, stats as usize as u64)
                    .u(5, next_chunk as usize as u64)
                    .i(0, i64::from(nkeys))
                    .i(1, chunk_arg as usize as i64);
                unsafe { gord_op(6, &mut fc) }
            })();
            let dr = unsafe { host_mcxt_delete(cx) };
            r.and(dr)?;
        }
        Ok(())
    })
}
