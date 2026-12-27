//! `SiftFfiFrame` (`host_pg/ffi_pg.h`): raise a failed Rust status as a PostgreSQL error.

use core::ffi::c_void;
use core::ptr;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use super::externs::sift_pg_raise_status;

/// C-ABI mirror of `SiftFfiFrame` in `host_pg/ffi_pg.h` (32 bytes).
#[repr(C)]
#[derive(Debug, Default)]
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

/// Initializes only the 24-byte header and leading NUL bytes in-place,
/// avoiding a 1,304-byte stack copy on every `pg_rs_call_raw` / `pg_result_raw`.
#[inline(always)]
fn init_err_header(
    slot: &mut core::mem::MaybeUninit<sift_abi::SiftErrBufUninit>,
) -> *mut SiftErrBuf {
    let base = slot.as_mut_ptr();
    // SAFETY: `base` points to valid, aligned stack storage for `SiftErrBufUninit`.
    unsafe {
        core::ptr::addr_of_mut!((*base).status).write(SiftStatus::Ok as u32);
        core::ptr::addr_of_mut!((*base).arg0).write(0);
        core::ptr::addr_of_mut!((*base).arg1).write(0);
        core::ptr::addr_of_mut!((*base).msg_len).write(0);
        core::ptr::addr_of_mut!((*base).detail_len).write(0);
        core::ptr::addr_of_mut!((*base).hint_len).write(0);
        core::ptr::addr_of_mut!((*base).msg).cast::<u8>().write(0);
        core::ptr::addr_of_mut!((*base).detail)
            .cast::<u8>()
            .write(0);
        core::ptr::addr_of_mut!((*base).hint).cast::<u8>().write(0);
    }
    base.cast::<SiftErrBuf>()
}

#[inline(never)]
unsafe fn pg_rs_call_raw(
    rel: *mut HostRel,
    data: *mut c_void,
    call: unsafe fn(*mut c_void, *mut SiftErrBuf) -> SiftStatus,
) {
    let mut frame = CSiftFfiFrame::default();
    let mut eb_slot = core::mem::MaybeUninit::<sift_abi::SiftErrBufUninit>::uninit();
    let eb_ptr = init_err_header(&mut eb_slot);
    // SAFETY: pushes and pops the stack `SiftFfiFrame` around `call`.
    let st = unsafe {
        sift_ffi_frame_push(&mut frame, rel);
        let st = call(data, eb_ptr);
        sift_ffi_frame_pop(&mut frame);
        st
    };
    if st != SiftStatus::Ok {
        // SAFETY: `call` has returned and dropped all Rust locals; `sift_pg_raise_status` diverges
        // and only reads initialized header/NUL-terminated string fields of `eb`.
        unsafe { sift_pg_raise_status((&raw mut frame).cast::<c_void>(), st, eb_ptr) };
    }
}

#[inline(never)]
unsafe fn pg_result_raw(
    rel: *mut HostRel,
    data: *mut c_void,
    call: unsafe fn(*mut c_void) -> Result<(), sift_host::SiftError>,
) {
    let mut frame = CSiftFfiFrame::default();
    let mut eb_slot = core::mem::MaybeUninit::<sift_abi::SiftErrBufUninit>::uninit();
    let eb_ptr = eb_slot.as_mut_ptr().cast::<SiftErrBuf>();
    // SAFETY: pushes frame, catches panics/errors into `eb_ptr` (only written on Err/panic by
    // `write_error`/`report_panic`, which fully initialize header + NUL-terminated fields), pops, then raises.
    let st = unsafe {
        sift_ffi_frame_push(&mut frame, rel);
        let st = crate::guard::run_ffi_raw(eb_ptr, data, call);
        sift_ffi_frame_pop(&mut frame);
        st
    };
    if st != SiftStatus::Ok {
        // SAFETY: `call` has returned and dropped all Rust locals; `sift_pg_raise_status` diverges.
        unsafe { sift_pg_raise_status((&raw mut frame).cast::<c_void>(), st, eb_ptr) };
    }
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
    let mut frame = CSiftFfiFrame::default();
    let mut eb = SiftErrBuf::default();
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
    unsafe fn invoke<F: FnOnce(*mut SiftErrBuf) -> SiftStatus>(
        data: *mut c_void,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus {
        // SAFETY: `data` points to an initialized `ManuallyDrop<F>` invoked once.
        let func = unsafe { ptr::read(data.cast::<F>()) };
        func(eb)
    }
    let mut f = core::mem::ManuallyDrop::new(f);
    // SAFETY: the caller upholds `pg_rs_call_or`'s contract.
    unsafe { pg_rs_call_raw(rel, (&raw mut f).cast::<c_void>(), invoke::<F>) };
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
pub unsafe fn pg_rs_call_out<T, F: FnOnce(&mut T, *mut SiftErrBuf) -> SiftStatus>(
    rel: *mut HostRel,
    out: T,
    f: F,
) -> T {
    unsafe fn invoke<T, F: FnOnce(&mut T, *mut SiftErrBuf) -> SiftStatus>(
        data: *mut c_void,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus {
        // SAFETY: `data` points to a live `OutCall<T, F>` invoked once.
        let ctx = unsafe { &mut *data.cast::<OutCall<T, F>>() };
        let func = unsafe { core::mem::ManuallyDrop::take(&mut ctx.f) };
        func(&mut ctx.out, eb)
    }
    let mut ctx = OutCall {
        out,
        f: core::mem::ManuallyDrop::new(f),
    };
    // SAFETY: `pg_rs_call_raw` guarantees `f` returns before any PG error raise.
    unsafe { pg_rs_call_raw(rel, (&raw mut ctx).cast::<c_void>(), invoke::<T, F>) };
    ctx.out
}

/// Runs fallible Rust work inside the PostgreSQL error frame.
///
/// # Safety
/// As [`pg_rs_call_or`].
#[inline]
pub unsafe fn pg_result<F: FnOnce() -> Result<(), sift_host::SiftError>>(rel: *mut HostRel, f: F) {
    unsafe fn invoke<F: FnOnce() -> Result<(), sift_host::SiftError>>(
        data: *mut c_void,
    ) -> Result<(), sift_host::SiftError> {
        // SAFETY: `data` points to an initialized `ManuallyDrop<F>` invoked once.
        let func = unsafe { ptr::read(data.cast::<F>()) };
        func()
    }
    let mut f = core::mem::ManuallyDrop::new(f);
    // SAFETY: the frame owns the writable buffer and catches panics before popping.
    unsafe { pg_result_raw(rel, (&raw mut f).cast::<c_void>(), invoke::<F>) };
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
        data: *mut c_void,
    ) -> Result<(), sift_host::SiftError> {
        // SAFETY: `data` points to a live `OutCall<T, F>` invoked once.
        let ctx = unsafe { &mut *data.cast::<OutCall<T, F>>() };
        let func = unsafe { core::mem::ManuallyDrop::take(&mut ctx.f) };
        func(&mut ctx.out)
    }
    let mut ctx = OutCall {
        out,
        f: core::mem::ManuallyDrop::new(f),
    };
    // SAFETY: the caller upholds the frame contract.
    unsafe { pg_result_raw(rel, (&raw mut ctx).cast::<c_void>(), invoke::<T, F>) };
    ctx.out
}

/// Backend operations without a relation to attach to a PostgreSQL error.
pub mod global {
    use super::{SiftErrBuf, SiftStatus, ptr};
    use sift_host::SiftError;

    /// # Safety
    /// As [`super::pg_rs_call_or`].
    #[inline]
    pub unsafe fn call(f: impl FnOnce(*mut SiftErrBuf) -> SiftStatus) {
        unsafe { super::pg_rs_call(ptr::null_mut(), f) }
    }

    /// # Safety
    /// As [`super::pg_rs_call_or`].
    #[inline]
    pub unsafe fn call_out<T>(out: T, f: impl FnOnce(&mut T, *mut SiftErrBuf) -> SiftStatus) -> T {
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
