//! Thin C-ABI FFI entrypoint for `src/host_pg/plan_bridge_range_win.c`
//! (`sift_scope_run(60, ...)` -> `sift_rs_scope_ops_run`), delegating to
//! `sift_vec::scope_plan_ops::rewrite_keyrels_host::run_scope_rewrite`.

use core::ffi::{c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_vec::scope_plan_ops::rewrite_keyrels_host::run_scope_rewrite;

use crate::f2::scope::exec::cte_left::{PgAstCb, PgExtCb, run_pg_host_ffi};

/// Safe-Rust dispatcher invoked by `agg_plan_pg_scope.c::sift_scope_run`
/// (currently entry `60` from `plan_bridge_range_win.c`).
///
/// # Safety
/// Callback pointers and slice/output buffers must satisfy their C caller contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_ops_run(
    entry: u32,
    ctx: *mut c_void,
    pg_cb: PgAstCb,
    ext_cb: Option<PgExtCb>,
    args: *const u64,
    n_args: c_int,
    out_vals: *mut u64,
    out_cap: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds callback and buffer contracts for `run_pg_host_ffi`.
    unsafe {
        run_pg_host_ffi(
            ctx,
            pg_cb,
            ext_cb,
            args,
            n_args,
            core::ptr::null(),
            0,
            core::ptr::null(),
            0,
            out_vals,
            out_cap,
            err,
            |host, a, _, _, ov| {
                let g0 = a.first().copied().unwrap_or(0);
                let mut res = [0u64; 4];
                if entry == 60 {
                    res[0] = u64::from(run_scope_rewrite(host, g0)?);
                }
                for (dst, &src) in ov.iter_mut().zip(res.iter()) {
                    *dst = src;
                }
                Ok(())
            },
        )
    }
}
