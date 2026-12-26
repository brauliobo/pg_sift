//! Thin C-ABI FFI bridge for `sift_cost::plan_tail` backed by `SIFT_HOST_TRY`
//! callbacks (`sift_pt_pg_cb` + optional module-local `ext_cb`).

use core::ffi::{c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_cost::plan_tail::host::{PT_OP_MUTATE_CHILDREN, PlanTailHost};
use sift_cost::plan_tail::run_plan_tail_entry;
use sift_host::SiftError;

use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

/// Shared PG AST/Plan/Path callback (`sift_pt_pg_cb`, wrapped in `SIFT_HOST_TRY`).
pub type PtPgCb = unsafe extern "C" fn(
    ctx: *mut c_void,
    op: u32,
    a: u64,
    b: u64,
    c: u64,
    d: c_int,
    in_u64: *const u64,
    n_u64: c_int,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus;

/// Optional module-local extension callback (wrapped in `SIFT_HOST_TRY`).
pub type PtExtCb = unsafe extern "C" fn(
    ctx: *mut c_void,
    op: u32,
    a: u64,
    b: u64,
    c: u64,
    d: c_int,
    in_u64: *const u64,
    n_u64: c_int,
    in_i32: *const i32,
    n_i32: c_int,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus;

#[derive(Debug)]
struct PtCallbackHost {
    ctx: *mut c_void,
    pg_cb: PtPgCb,
    ext_cb: Option<PtExtCb>,
}

impl PlanTailHost for PtCallbackHost {
    type Error = SiftError;

    fn pg(&self, op: u32, a: u64, b: u64, c: u64, d: i32) -> Result<[u64; 4], Self::Error> {
        let mut out = [0u64; 4];
        crate::guard::host_try_uninit(|eb| {
            // SAFETY: `self.pg_cb` is a valid `SIFT_HOST_TRY`-wrapped C callback.
            unsafe {
                (self.pg_cb)(
                    self.ctx,
                    op,
                    a,
                    b,
                    c,
                    d,
                    core::ptr::null(),
                    0,
                    out.as_mut_ptr(),
                    eb,
                )
            }
        })?;
        Ok(out)
    }

    fn ext(
        &self,
        op: u32,
        a: u64,
        b: u64,
        c: u64,
        d: i32,
        in_u64: &[u64],
        in_i32: &[i32],
    ) -> Result<[u64; 4], Self::Error> {
        let mut out = [0u64; 4];
        if let Some(cb) = self.ext_cb {
            crate::guard::host_try(|eb| {
                // SAFETY: `cb` is a valid `SIFT_HOST_TRY`-wrapped C callback; slices match lengths.
                unsafe {
                    cb(
                        self.ctx,
                        op,
                        a,
                        b,
                        c,
                        d,
                        in_u64.as_ptr(),
                        in_u64.len() as c_int,
                        in_i32.as_ptr(),
                        in_i32.len() as c_int,
                        out.as_mut_ptr(),
                        eb,
                    )
                }
            })?;
        }
        Ok(out)
    }

    fn mutate_children(&self, node: u64, new_children: &[u64]) -> Result<u64, Self::Error> {
        let mut out = [0u64; 4];
        crate::guard::host_try_uninit(|eb| {
            // SAFETY: `self.pg_cb` is a valid `SIFT_HOST_TRY`-wrapped C callback; slice matches length.
            unsafe {
                (self.pg_cb)(
                    self.ctx,
                    PT_OP_MUTATE_CHILDREN,
                    node,
                    0,
                    0,
                    0,
                    new_children.as_ptr(),
                    new_children.len() as c_int,
                    out.as_mut_ptr(),
                    eb,
                )
            }
        })?;
        Ok(out[0])
    }
}

/// Runs one `sift_cost::plan_tail` engine entry with PG AST callbacks.
///
/// # Safety
/// `pg_cb` must be a valid `SIFT_HOST_TRY`-wrapped callback; `args` / `out` must match
/// their passed lengths; `err` must be null or a valid writable `SiftErrBuf`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pt_run(
    entry: u32,
    ctx: *mut c_void,
    pg_cb: PtPgCb,
    ext_cb: Option<PtExtCb>,
    args: *const u64,
    n_args: c_int,
    out: *mut u64,
    out_cap: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees `args` and `out` cover `n_args` and `out_cap` elements.
        let (a, o) = unsafe {
            (
                opt_slice(args, n_args.max(0) as usize),
                opt_slice_mut(out, out_cap.max(0) as usize),
            )
        };
        let host = PtCallbackHost { ctx, pg_cb, ext_cb };
        run_plan_tail_entry(entry, &host, a, o)
    })
}
