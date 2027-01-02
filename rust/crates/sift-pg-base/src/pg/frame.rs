//! `SiftFfiFrame` (`host_pg/ffi_pg.h`): raise a failed Rust status as a PostgreSQL error.

use core::ptr;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use super::entry;
use crate::kept;

/// C-ABI mirror of `SiftFfiFrame` in `host_pg/ffi_pg.h` (24 bytes).
#[repr(C)]
#[derive(Debug, Default)]
pub struct CSiftFfiFrame {
    pub prev: *mut CSiftFfiFrame,
    pub caller_cx: *mut sift_abi::HostMemCtx,
    pub rel: *mut HostRel,
}

unsafe extern "C" {
    pub(crate) fn sift_ffi_frame_push(f: *mut CSiftFfiFrame, rel: *mut HostRel) -> bool;
    pub(crate) fn sift_ffi_frame_pop(f: *mut CSiftFfiFrame);
    pub(crate) fn sift_ffi_frame_run(f: *mut CSiftFfiFrame, body: crate::callback::HostCallback, arg: *mut ());
}

/// Runs `f` below a frame. A panic becomes the error of the call, so that the frame is always popped.
#[inline]
fn catch_panic(eb: &mut SiftErrBuf, f: impl FnOnce(&mut SiftErrBuf) -> SiftStatus) -> SiftStatus {
    std::panic::catch_unwind(core::panic::AssertUnwindSafe(|| {
        crate::fault::visit(core::any::type_name_of_val(&f));
        f(eb)
    }))
    .unwrap_or_else(|payload| panicked(eb, payload))
}

#[cold]
#[inline(never)]
fn panicked(eb: &mut SiftErrBuf, payload: Box<dyn core::any::Any + Send>) -> SiftStatus {
    drop(payload);
    eb.set(SiftStatus::ErrPanic, &crate::guard::last_panic(), "", "");
    SiftStatus::ErrPanic
}

#[inline(never)]
unsafe fn pg_rs_call_raw(rel: *mut HostRel, data: *mut u8, call: unsafe fn(*mut u8, &mut SiftErrBuf) -> SiftStatus) {
    let mut frame = core::mem::MaybeUninit::<CSiftFfiFrame>::uninit();
    let mut buf = SiftErrBuf::uninit_header();
    // SAFETY: `framed` fills `frame` and takes it off the stack, and an error of `call` is raised after it has returned.
    // The buffer is used as in `call_host`.
    unsafe {
        let st = crate::guard::framed(frame.as_mut_ptr(), rel, || call(data, &mut buf));
        if !st.is_ok() || kept::any() {
            crate::guard::pg_call_settle(frame.as_mut_ptr(), st, &mut buf);
        }
    }
}

/// Calls `f` under a frame naming `rel`, raising on a failed status.
///
/// # Safety
/// Must be called from a PostgreSQL thread with zero live Rust `Drop` values on the stack.
#[inline]
pub unsafe fn pg_rs_call<F: FnOnce(&mut SiftErrBuf) -> SiftStatus>(rel: *mut HostRel, f: F) {
    // SAFETY: the caller upholds the frame contract.
    unsafe { pg_rs_call_out(rel, (), |(), eb| f(eb)) }
}

struct OutCall<T, F> {
    out: T,
    f: core::mem::ManuallyDrop<F>,
}

/// Rust equivalent of `T out = init; SIFT_RS_CALL(rel, expr(&out, &_sift_eb)); return out;`.
///
/// # Safety
/// As [`pg_rs_call`].
#[inline]
pub unsafe fn pg_rs_call_out<T, F: FnOnce(&mut T, &mut SiftErrBuf) -> SiftStatus>(
    rel: *mut HostRel,
    out: T,
    f: F,
) -> T {
    unsafe fn invoke<T, F: FnOnce(&mut T, &mut SiftErrBuf) -> SiftStatus>(
        data: *mut u8,
        eb: &mut SiftErrBuf,
    ) -> SiftStatus {
        // SAFETY: `data` points to a live `OutCall<T, F>` invoked once.
        let (func, out) = unsafe {
            let ctx = &mut *data.cast::<OutCall<T, F>>();
            (core::mem::ManuallyDrop::take(&mut ctx.f), &mut ctx.out)
        };
        catch_panic(eb, |eb| {
            crate::fault::visit(core::any::type_name::<F>());
            func(out, eb)
        })
    }
    let mut ctx = OutCall { out, f: core::mem::ManuallyDrop::new(f) };
    // SAFETY: `pg_rs_call_raw` guarantees `f` returns before any PG error raise.
    unsafe { pg_rs_call_raw(rel, (&raw mut ctx).cast(), invoke::<T, F>) };
    ctx.out
}

/// Runs fallible Rust work inside the PostgreSQL error frame.
///
/// # Safety
/// As [`pg_rs_call`].
#[inline]
pub unsafe fn pg_result<F: FnOnce() -> Result<(), sift_host::SiftError>>(rel: *mut HostRel, f: F) {
    // SAFETY: the caller upholds the frame contract.
    unsafe { entry::run(rel, || Ok(f()?)) }
}

/// # Safety
/// As [`pg_rs_call`].
#[inline]
pub unsafe fn pg_result_out<T, F: FnOnce(&mut T) -> Result<(), sift_host::SiftError>>(
    rel: *mut HostRel,
    mut out: T,
    f: F,
) -> T {
    let body = move || {
        f(&mut out)?;
        Ok(out)
    };
    // SAFETY: the caller upholds the frame contract.
    unsafe { entry::run(rel, body) }
}

/// Runs fallible Rust work inside the PostgreSQL error frame for an optional relation.
#[inline]
pub fn pg_result_on<F: FnOnce() -> Result<(), sift_host::SiftError>>(rel: Option<&HostRel>, f: F) {
    // SAFETY: `rel` is None or a live open relation.
    unsafe { pg_result(rel.map_or(ptr::null_mut(), HostRel::as_ptr), f) }
}

/// Runs fallible Rust work returning `T` inside the PostgreSQL error frame for an optional relation.
#[inline]
pub fn pg_result_out_on<T, F: FnOnce(&mut T) -> Result<(), sift_host::SiftError>>(
    rel: Option<&HostRel>,
    out: T,
    f: F,
) -> T {
    // SAFETY: `rel` is None or a live open relation.
    unsafe { pg_result_out(rel.map_or(ptr::null_mut(), HostRel::as_ptr), out, f) }
}

/// Runs status-returning Rust work inside the PostgreSQL error frame for an optional relation.
#[inline]
pub fn pg_rs_call_on<F: FnOnce(&mut SiftErrBuf) -> SiftStatus>(rel: Option<&HostRel>, f: F) {
    // SAFETY: `rel` is None or a live open relation.
    unsafe { pg_rs_call(rel.map_or(ptr::null_mut(), HostRel::as_ptr), f) }
}

/// Runs status-returning Rust work returning `T` inside the PostgreSQL error frame for an optional relation.
#[inline]
pub fn pg_rs_call_out_on<T, F: FnOnce(&mut T, &mut SiftErrBuf) -> SiftStatus>(
    rel: Option<&HostRel>,
    out: T,
    f: F,
) -> T {
    // SAFETY: `rel` is None or a live open relation.
    unsafe { pg_rs_call_out(rel.map_or(ptr::null_mut(), HostRel::as_ptr), out, f) }
}

/// Backend operations without a relation to attach to a PostgreSQL error.
pub mod global {
    use super::{SiftErrBuf, SiftStatus, ptr};
    use sift_host::SiftError;

    /// # Safety
    /// As [`super::pg_rs_call`].
    #[inline]
    pub fn call(f: impl FnOnce(&mut SiftErrBuf) -> SiftStatus) {
        unsafe { super::pg_rs_call(ptr::null_mut(), f) }
    }

    /// # Safety
    /// As [`super::pg_rs_call`].
    #[inline]
    pub fn call_out<T>(out: T, f: impl FnOnce(&mut T, &mut SiftErrBuf) -> SiftStatus) -> T {
        unsafe { super::pg_rs_call_out(ptr::null_mut(), out, f) }
    }

    /// # Safety
    /// As [`super::pg_rs_call`].
    #[inline]
    pub fn result(f: impl FnOnce() -> Result<(), SiftError>) {
        unsafe { super::pg_result(ptr::null_mut(), f) }
    }

    /// # Safety
    /// As [`super::pg_rs_call`].
    #[inline]
    pub fn result_out<T>(out: T, f: impl FnOnce(&mut T) -> Result<(), SiftError>) -> T {
        unsafe { super::pg_result_out(ptr::null_mut(), out, f) }
    }
}
