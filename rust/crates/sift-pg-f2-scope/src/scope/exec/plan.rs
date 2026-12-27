use crate::f2::scope::exec::cte_left::{PgAstCb, PgExtCb, run_pg_host_ffi};
use core::ffi::{c_int, c_void};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_vec::scope_plan::rewrite_keyrels::run_scope_rewrite;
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
