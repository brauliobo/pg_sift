//! Shared `PgCallbackHost` and `run_pg_host_ffi` helper for PG AST callback FFI
//! (`f2f_scope_unnest_ffi::scope_plan_ffi`).

use core::ffi::{c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_vec::cte_plan_ops::pg_host::PgAstHost;

use crate::guard::{opt_slice, opt_slice_mut};

/// Shared generic PG AST callback signature (`sift_cte_pg_cb`, wrapped in `SIFT_HOST_TRY`).
pub type PgAstCb = unsafe extern "C" fn(
    ctx: *mut c_void,
    op: u32,
    a: u64,
    b: u64,
    c: c_int,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus;

/// Optional module-local extension callback signature (`wrapped in SIFT_HOST_TRY`).
pub type PgExtCb = unsafe extern "C" fn(
    ctx: *mut c_void,
    op: u32,
    a: u64,
    b: u64,
    c: c_int,
    in_u64: *const u64,
    n_u64: c_int,
    in_i32: *const i32,
    n_i32: c_int,
    io_u8: *mut u8,
    n_u8: c_int,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus;

/// Shared [`PgAstHost`] implementation backed by `sift_cte_pg_cb` + optional `ext_cb`.
#[derive(Debug)]
pub struct PgCallbackHost {
    pub ctx: *mut c_void,
    pub pg_cb: PgAstCb,
    pub ext_cb: Option<PgExtCb>,
}

impl PgAstHost for PgCallbackHost {
    type Error = SiftError;

    fn pg(&self, op: u32, a: u64, b: u64, c: i32) -> Result<[u64; 4], Self::Error> {
        let mut out = [0u64; 4];
        crate::guard::host_try_uninit(|eb| {
            // SAFETY: `self.pg_cb` is a valid C callback wrapped in `SIFT_HOST_TRY`.
            unsafe { (self.pg_cb)(self.ctx, op, a, b, c, out.as_mut_ptr(), eb) }
        })?;
        Ok(out)
    }

    fn ext(
        &self,
        op: u32,
        a: u64,
        b: u64,
        c: i32,
        in_u64: &[u64],
        in_i32: &[i32],
        io_u8: &mut [u8],
    ) -> Result<[u64; 4], Self::Error> {
        let mut out = [0u64; 4];
        let Some(ecb) = self.ext_cb else {
            return Ok(out);
        };
        crate::guard::host_try_uninit(|eb| {
            // SAFETY: `ecb` is a valid C callback wrapped in `SIFT_HOST_TRY`; slices match counts.
            unsafe {
                ecb(
                    self.ctx,
                    op,
                    a,
                    b,
                    c,
                    in_u64.as_ptr(),
                    in_u64.len() as c_int,
                    in_i32.as_ptr(),
                    in_i32.len() as c_int,
                    io_u8.as_mut_ptr(),
                    io_u8.len() as c_int,
                    out.as_mut_ptr(),
                    eb,
                )
            }
        })?;
        Ok(out)
    }
}

/// Shared `ffi_guard!` runner unpacking `(args, u64s, i32s, out)` slices and constructing
/// a [`PgCallbackHost`] for scope FFI entry points.
///
/// # Safety
/// All pointer/length pairs and callback pointers must satisfy their C caller contracts.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn run_pg_host_ffi<F>(
    ctx: *mut c_void,
    pg_cb: PgAstCb,
    ext_cb: Option<PgExtCb>,
    args: *const u64,
    n_args: c_int,
    u64s: *const u64,
    n_u64s: c_int,
    i32s: *const i32,
    n_i32s: c_int,
    out_vals: *mut u64,
    out_cap: c_int,
    err: *mut SiftErrBuf,
    f: F,
) -> SiftStatus
where
    F: FnOnce(&mut PgCallbackHost, &[u64], &[u64], &[i32], &mut [u64]) -> Result<(), SiftError>,
{
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        {
            let _f = || {
                let (a, us, is, ov) = (
                    opt_slice(args, n_args.max(0) as usize),
                    opt_slice(u64s, n_u64s.max(0) as usize),
                    opt_slice(i32s, n_i32s.max(0) as usize),
                    opt_slice_mut(out_vals, out_cap.max(0) as usize),
                );
                let mut host = PgCallbackHost { ctx, pg_cb, ext_cb };
                f(&mut host, a, us, is, ov)
            };
            crate::guard::run_ffi(err, _f)
        }
    }
}
