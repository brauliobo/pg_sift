//! `SiftFfiFrame` (`src/host_pg/ffi_pg.h`): raise a failed Rust status as a PostgreSQL error.

use core::ffi::c_void;
use core::ptr;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use super::externs::sift_pg_raise_status;

/// C-ABI mirror of `SiftFfiFrame` in `src/host_pg/ffi_pg.h` (32 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftFfiFrame {
    pub prev: *mut CSiftFfiFrame,
    pub caller_cx: *mut sift_abi::HostMemCtx,
    pub saved_err: *mut c_void,
    pub rel: *mut HostRel,
}

unsafe extern "C" {
    pub fn sift_ffi_frame_push(f: *mut CSiftFfiFrame, rel: *mut HostRel);
    pub fn sift_ffi_frame_pop(f: *mut CSiftFfiFrame);
}

/// Calls `f` under a frame naming `rel`; a failed status runs `before_raise`, then raises.
///
/// # Safety
/// Must be called from a PostgreSQL thread with zero live Rust `Drop` values on the stack.
pub unsafe fn pg_rs_call_or<F, R>(rel: *mut HostRel, f: F, before_raise: R)
where
    F: FnOnce(*mut SiftErrBuf) -> SiftStatus,
    R: FnOnce(SiftStatus, &SiftErrBuf),
{
    let mut frame = CSiftFfiFrame {
        prev: ptr::null_mut(),
        caller_cx: ptr::null_mut(),
        saved_err: ptr::null_mut(),
        rel: ptr::null_mut(),
    };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: pushes and pops the stack `SiftFfiFrame` around `f`.
    let st = unsafe {
        sift_ffi_frame_push(&mut frame, rel);
        let st = f(&mut eb);
        sift_ffi_frame_pop(&mut frame);
        st
    };
    if st != SiftStatus::Ok {
        before_raise(st, &eb);
        // SAFETY: `f` has returned and dropped all Rust locals; `sift_pg_raise_status` diverges.
        unsafe { sift_pg_raise_status((&raw mut frame).cast::<c_void>(), st, &eb) };
    }
}

/// [`pg_rs_call_or`] with nothing to do before the raise.
///
/// # Safety
/// As [`pg_rs_call_or`].
#[inline]
pub unsafe fn pg_rs_call<F: FnOnce(*mut SiftErrBuf) -> SiftStatus>(rel: *mut HostRel, f: F) {
    // SAFETY: the caller upholds `pg_rs_call_or`'s contract.
    unsafe { pg_rs_call_or(rel, f, |_, _| {}) };
}

/// Rust equivalent of `T out = init; SIFT_RS_CALL(rel, expr(&out, &_sift_eb)); return out;`.
///
/// # Safety
/// As [`pg_rs_call_or`].
#[inline]
pub unsafe fn pg_rs_call_out<T, F: FnOnce(&mut T, *mut SiftErrBuf) -> SiftStatus>(
    rel: *mut HostRel,
    mut out: T,
    f: F,
) -> T {
    // SAFETY: `pg_rs_call` guarantees `f` returns before any PG error raise.
    unsafe { pg_rs_call(rel, |eb| f(&mut out, eb)) };
    out
}

/// Runs fallible Rust work inside the PostgreSQL error frame.
///
/// # Safety
/// As [`pg_rs_call_or`].
#[inline]
pub unsafe fn pg_result(rel: *mut HostRel, f: impl FnOnce() -> Result<(), sift_host::SiftError>) {
    // SAFETY: the frame owns the writable buffer and catches panics before popping.
    unsafe { pg_rs_call(rel, |eb| crate::guard::run_ffi(eb, f)) }
}

/// # Safety
/// As [`pg_rs_call_or`].
#[inline]
pub unsafe fn pg_result_out<T>(
    rel: *mut HostRel,
    mut out: T,
    f: impl FnOnce(&mut T) -> Result<(), sift_host::SiftError>,
) -> T {
    // SAFETY: the caller upholds the frame contract.
    unsafe { pg_result(rel, || f(&mut out)) };
    out
}
