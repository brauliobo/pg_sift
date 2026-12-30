//! `SiftFfiFrame` (`host_pg/ffi_pg.h`): raise a failed Rust status as a PostgreSQL error.

use core::ptr;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use super::externs::sift_pg_raise_status;
use crate::kept;

/// C-ABI mirror of `SiftFfiFrame` in `host_pg/ffi_pg.h` (32 bytes).
#[repr(C)]
#[derive(Debug, Default)]
pub struct CSiftFfiFrame {
    pub prev: *mut CSiftFfiFrame,
    pub caller_cx: *mut sift_abi::HostMemCtx,
    pub saved_err: *mut u8,
    pub rel: *mut HostRel,
}

unsafe extern "C" {
    pub fn sift_ffi_frame_push(f: *mut CSiftFfiFrame, rel: *mut HostRel);
    pub fn sift_ffi_frame_pop(f: *mut CSiftFfiFrame);
}

#[inline(never)]
unsafe fn pg_rs_call_raw(rel: *mut HostRel, data: *mut u8, call: unsafe fn(*mut u8, &mut SiftErrBuf) -> SiftStatus) {
    let mut frame = core::mem::MaybeUninit::<CSiftFfiFrame>::uninit();
    // SAFETY: `pg_call_with_err_buf` pushes (initializing all fields) and pops `frame`,
    // leases a pooled `SiftErrBuf`, and raises via `sift_pg_raise_status` on error after releasing the lease.
    unsafe { crate::guard::pg_call_with_err_buf(frame.as_mut_ptr(), rel, data, call) };
}

#[cold]
#[inline(never)]
unsafe fn pg_result_raise_err(frame_ptr: *mut CSiftFfiFrame, e: sift_host::SiftError) -> ! {
    let mut eb = SiftErrBuf::zero();
    // SAFETY: `eb` is initialized and writable; drop `e` before `sift_pg_raise_status` diverges.
    let st = unsafe { crate::guard::write_error(&raw mut eb, &e) };
    drop(e);
    let st = kept::settle(st, Some(&mut eb));
    kept::take();
    unsafe { sift_pg_raise_status(frame_ptr.cast(), st, &raw const eb) };
}

#[cold]
#[inline(never)]
unsafe fn pg_result_raise_panic(frame_ptr: *mut CSiftFfiFrame, text: String) -> ! {
    kept::take();
    let mut eb = SiftErrBuf::zero();
    eb.set(SiftStatus::ErrPanic, &text, "", "");
    drop(text);
    // SAFETY: `eb` is initialized and no value on this stack needs a drop.
    unsafe { sift_pg_raise_status(frame_ptr.cast(), SiftStatus::ErrPanic, &raw const eb) };
}

#[inline(never)]
unsafe fn pg_result_raw(
    rel: *mut HostRel,
    data: *mut u8,
    call: unsafe fn(*mut u8) -> Result<(), sift_host::SiftError>,
) {
    let mut frame = core::mem::MaybeUninit::<CSiftFfiFrame>::uninit();
    let frame_ptr = frame.as_mut_ptr();
    // SAFETY: `sift_ffi_frame_push` initializes every field of `frame_ptr`, `catch_unwind`
    // catches panics before `sift_ffi_frame_pop`, and errors/panics materialize `SiftErrBuf`
    // only on the cold path before diverging via `sift_pg_raise_status`.
    unsafe {
        sift_ffi_frame_push(frame_ptr, rel);
        let outcome = std::panic::catch_unwind(core::panic::AssertUnwindSafe(|| call(data)));
        sift_ffi_frame_pop(frame_ptr);
        match outcome {
            Ok(Ok(())) => {
                if let Some(text) = kept::take() {
                    pg_result_raise_panic(frame_ptr, text);
                }
            }
            Ok(Err(e)) => pg_result_raise_err(frame_ptr, e),
            Err(payload) => {
                drop(payload);
                pg_result_raise_panic(frame_ptr, crate::guard::last_panic());
            }
        }
    }
}

/// Calls `f` under a frame naming `rel`; a failed status runs `before_raise`, then raises.
///
/// # Safety
/// Must be called from a PostgreSQL thread with zero live Rust `Drop` values on the stack.
pub unsafe fn pg_rs_call_or<F, R>(rel: *mut HostRel, f: F, before_raise: R)
where
    F: FnOnce(&mut SiftErrBuf) -> SiftStatus,
    R: FnOnce(SiftStatus, &SiftErrBuf),
{
    let mut frame = CSiftFfiFrame::default();
    let mut eb = SiftErrBuf::default();
    // SAFETY: pushes and pops the stack `SiftFfiFrame` around `f`.
    let st = unsafe {
        sift_ffi_frame_push(&mut frame, rel);
        let st = f(&mut eb);
        sift_ffi_frame_pop(&mut frame);
        kept::settle(st, Some(&mut eb))
    };
    if st != SiftStatus::Ok {
        kept::take();
        before_raise(st, &eb);
        // SAFETY: `f` has returned and dropped all Rust locals; `sift_pg_raise_status` diverges.
        unsafe { sift_pg_raise_status((&raw mut frame).cast(), st, &eb) };
    }
}

/// [`pg_rs_call_or`] with nothing to do before the raise.
///
/// # Safety
/// As [`pg_rs_call_or`].
#[inline]
pub unsafe fn pg_rs_call<F: FnOnce(&mut SiftErrBuf) -> SiftStatus>(rel: *mut HostRel, f: F) {
    unsafe fn invoke<F: FnOnce(&mut SiftErrBuf) -> SiftStatus>(data: *mut u8, eb: &mut SiftErrBuf) -> SiftStatus {
        // SAFETY: `data` points to an initialized, aligned `ManuallyDrop<F>` invoked once.
        let func = unsafe { core::mem::ManuallyDrop::take(&mut *data.cast::<core::mem::ManuallyDrop<F>>()) };
        func(eb)
    }
    let mut f = core::mem::ManuallyDrop::new(f);
    // SAFETY: the caller upholds `pg_rs_call_or`'s contract.
    unsafe { pg_rs_call_raw(rel, (&raw mut f).cast(), invoke::<F>) };
}

struct OutCall<T, F> {
    out: T,
    f: core::mem::ManuallyDrop<F>,
}

/// Rust equivalent of `T out = init; SIFT_RS_CALL(rel, expr(&out, &_sift_eb)); return out;`.
///
/// # Safety
/// As [`pg_rs_call_or`].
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
        let ctx = unsafe { &mut *data.cast::<OutCall<T, F>>() };
        let func = unsafe { core::mem::ManuallyDrop::take(&mut ctx.f) };
        func(&mut ctx.out, eb)
    }
    let mut ctx = OutCall { out, f: core::mem::ManuallyDrop::new(f) };
    // SAFETY: `pg_rs_call_raw` guarantees `f` returns before any PG error raise.
    unsafe { pg_rs_call_raw(rel, (&raw mut ctx).cast(), invoke::<T, F>) };
    ctx.out
}

/// Runs fallible Rust work inside the PostgreSQL error frame.
///
/// # Safety
/// As [`pg_rs_call_or`].
#[inline]
pub unsafe fn pg_result<F: FnOnce() -> Result<(), sift_host::SiftError>>(rel: *mut HostRel, f: F) {
    unsafe fn invoke<F: FnOnce() -> Result<(), sift_host::SiftError>>(
        data: *mut u8,
    ) -> Result<(), sift_host::SiftError> {
        // SAFETY: `data` points to an initialized, aligned `ManuallyDrop<F>` invoked once.
        let func = unsafe { core::mem::ManuallyDrop::take(&mut *data.cast::<core::mem::ManuallyDrop<F>>()) };
        func()
    }
    let mut f = core::mem::ManuallyDrop::new(f);
    // SAFETY: the frame owns the writable buffer and catches panics before popping.
    unsafe { pg_result_raw(rel, (&raw mut f).cast(), invoke::<F>) };
}

/// # Safety
/// As [`pg_rs_call_or`].
#[inline]
pub unsafe fn pg_result_out<T, F: FnOnce(&mut T) -> Result<(), sift_host::SiftError>>(
    rel: *mut HostRel,
    out: T,
    f: F,
) -> T {
    unsafe fn invoke<T, F: FnOnce(&mut T) -> Result<(), sift_host::SiftError>>(
        data: *mut u8,
    ) -> Result<(), sift_host::SiftError> {
        // SAFETY: `data` points to a live `OutCall<T, F>` invoked once.
        let ctx = unsafe { &mut *data.cast::<OutCall<T, F>>() };
        let func = unsafe { core::mem::ManuallyDrop::take(&mut ctx.f) };
        func(&mut ctx.out)
    }
    let mut ctx = OutCall { out, f: core::mem::ManuallyDrop::new(f) };
    // SAFETY: the caller upholds the frame contract.
    unsafe { pg_result_raw(rel, (&raw mut ctx).cast(), invoke::<T, F>) };
    ctx.out
}

/// Raises the panic that a callback of this thread kept, if any. The caller holds no value that needs a drop.
pub fn raise_kept() {
    // SAFETY: the closure holds nothing, and the frame is popped before the raise.
    unsafe { pg_result(ptr::null_mut(), || Ok(())) };
}

/// Backend operations without a relation to attach to a PostgreSQL error.
pub mod global {
    use super::{SiftErrBuf, SiftStatus, ptr};
    use sift_host::SiftError;

    /// # Safety
    /// As [`super::pg_rs_call_or`].
    #[inline]
    pub unsafe fn call(f: impl FnOnce(&mut SiftErrBuf) -> SiftStatus) {
        unsafe { super::pg_rs_call(ptr::null_mut(), f) }
    }

    /// # Safety
    /// As [`super::pg_rs_call_or`].
    #[inline]
    pub unsafe fn call_out<T>(out: T, f: impl FnOnce(&mut T, &mut SiftErrBuf) -> SiftStatus) -> T {
        unsafe { super::pg_rs_call_out(ptr::null_mut(), out, f) }
    }

    /// # Safety
    /// As [`super::pg_rs_call_or`].
    #[inline]
    pub unsafe fn result(f: impl FnOnce() -> Result<(), SiftError>) {
        unsafe { super::pg_result(ptr::null_mut(), f) }
    }

    /// # Safety
    /// As [`super::pg_rs_call_or`].
    #[inline]
    pub unsafe fn result_out<T>(out: T, f: impl FnOnce(&mut T) -> Result<(), SiftError>) -> T {
        unsafe { super::pg_result_out(ptr::null_mut(), out, f) }
    }
}
