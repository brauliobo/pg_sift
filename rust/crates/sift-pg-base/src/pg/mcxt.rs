use super::error::pg_try;
use super::externs::{
    CurrentMemoryContext, MemoryContextDelete, MemoryContextMemAllocated, MemoryContextReset,
    sift_host_pg_mcxt_delete, sift_host_pg_mcxt_reset,
};
use core::ffi::c_void;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
#[inline]
pub unsafe fn mcxt_current() -> *mut HostMemCtx {
    unsafe { CurrentMemoryContext }
}
#[inline]
pub unsafe fn mcxt_switch(new_cx: *mut HostMemCtx) -> *mut HostMemCtx {
    unsafe {
        let old = CurrentMemoryContext;
        if !new_cx.is_null() {
            CurrentMemoryContext = new_cx;
        }
        old
    }
}
#[derive(Debug)]
pub struct PgMcxtGuard {
    prev: *mut HostMemCtx,
}
impl PgMcxtGuard {
    #[inline]
    pub unsafe fn switch(new_cx: *mut HostMemCtx) -> Self {
        let prev = unsafe { mcxt_switch(new_cx) };
        Self { prev }
    }
}
impl Drop for PgMcxtGuard {
    #[inline]
    fn drop(&mut self) {
        if !self.prev.is_null() {
            unsafe { CurrentMemoryContext = self.prev };
        }
    }
}

/// RAII owner for a PostgreSQL `MemoryContext`.
///
/// Deletes the context via `pg_mcxt_delete` on drop unless released via [`PgMemCtx::into_raw`].
#[derive(Debug)]
pub struct PgMemCtx {
    cx: *mut HostMemCtx,
}

impl PgMemCtx {
    #[inline]
    pub unsafe fn from_raw(cx: *mut HostMemCtx) -> Option<Self> {
        (!cx.is_null()).then_some(Self { cx })
    }

    #[inline]
    pub const fn as_ptr(&self) -> *mut HostMemCtx {
        self.cx
    }

    #[inline]
    pub unsafe fn switch(&self) -> PgMcxtGuard {
        unsafe { PgMcxtGuard::switch(self.cx) }
    }

    #[inline]
    pub unsafe fn reset(&self) {
        unsafe { pg_mcxt_reset(self.cx) };
    }

    #[inline]
    pub fn into_raw(mut self) -> *mut HostMemCtx {
        let cx = self.cx;
        self.cx = core::ptr::null_mut();
        cx
    }
}

impl Drop for PgMemCtx {
    #[inline]
    fn drop(&mut self) {
        if !self.cx.is_null() {
            unsafe { pg_mcxt_delete(self.cx) };
        }
    }
}
#[inline]
pub unsafe fn mcxt_reset(cx: *mut HostMemCtx) {
    if !cx.is_null() {
        unsafe { MemoryContextReset(cx) };
    }
}
#[inline]
pub unsafe fn mcxt_delete(cx: *mut HostMemCtx) {
    if !cx.is_null() {
        unsafe { MemoryContextDelete(cx) };
    }
}
#[inline]
pub unsafe fn mcxt_allocated(cx: *mut HostMemCtx, recurse: bool) -> usize {
    if cx.is_null() {
        0
    } else {
        unsafe { MemoryContextMemAllocated(cx, recurse) }
    }
}
#[inline]
pub unsafe fn host_mcxt_reset(cx: *mut HostMemCtx) -> Result<(), SiftError> {
    if cx.is_null() {
        return Ok(());
    }
    pg_try(|eb| unsafe { sift_host_pg_mcxt_reset(cx, eb) })
}
#[inline]
pub unsafe fn host_mcxt_delete(cx: *mut HostMemCtx) -> Result<(), SiftError> {
    if cx.is_null() {
        return Ok(());
    }
    pg_try(|eb| unsafe { sift_host_pg_mcxt_delete(cx, eb) })
}
#[inline]
pub unsafe fn pg_mcxt_reset(cx: *mut HostMemCtx) {
    if !cx.is_null() {
        let mut eb = sift_abi::SiftErrBufUninit::new();
        let _ = unsafe { sift_host_pg_mcxt_reset(cx, eb.as_mut_ptr()) };
    }
}
#[inline]
pub unsafe fn pg_mcxt_delete(cx: *mut HostMemCtx) {
    if !cx.is_null() {
        let mut eb = sift_abi::SiftErrBufUninit::new();
        let _ = unsafe { sift_host_pg_mcxt_delete(cx, eb.as_mut_ptr()) };
    }
}
pub fn pg_alloc_in(cx: *mut HostMemCtx, bytes: usize, zero: bool) -> Result<*mut u8, SiftError> {
    let mut eb = sift_abi::SiftErrBuf::default();
    let sz = bytes.max(1);
    // SAFETY: `sift_host_alloc` returns a valid pointer of `sz` bytes or null with `eb` populated.
    let ptr = unsafe { crate::c::sift_host_alloc(cx, core::ptr::null_mut(), sz, 0, zero, &mut eb) };
    if ptr.is_null() {
        return Err(crate::pg::err_from_buf(sift_abi::SiftStatus::ErrOom, &eb));
    }
    Ok(ptr.cast::<u8>())
}
#[inline]
pub fn pg_alloc_cur(bytes: usize, zero: bool) -> Result<*mut u8, SiftError> {
    pg_alloc_in(core::ptr::null_mut(), bytes, zero)
}

unsafe extern "C" {
    fn sift_leaf_own(
        cx: *mut HostMemCtx,
        ptr: *mut c_void,
        drop: unsafe extern "C" fn(*mut c_void),
        out: *mut *mut sift_abi::handles::SiftRsOwned,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
pub unsafe fn register_owned_wrap(
    cx: *mut HostMemCtx,
    wrap: *mut c_void,
    drop_fn: unsafe extern "C" fn(*mut c_void),
) -> Result<*mut sift_abi::handles::SiftRsOwned, SiftError> {
    unsafe {
        let mut owned = core::ptr::null_mut();
        let result = crate::host_result!(sift_leaf_own(cx, wrap, drop_fn, &mut owned));
        if let Err(error) = result {
            drop_fn(wrap);
            return Err(error);
        }
        Ok(owned)
    }
}

pub unsafe fn pg_own_box<T>(
    cx: *mut HostMemCtx,
    val: T,
) -> Result<(*mut T, *mut sift_abi::handles::SiftRsOwned), SiftError> {
    unsafe extern "C" fn drop_box<T>(ptr: *mut c_void) {
        // SAFETY: `ptr` was allocated by `Box::into_raw` below and is owned by the PG callback slot;
        // `ffi_catch_or!` prevents a panicking destructor from unwinding across `extern "C"`.
        crate::ffi_catch_or!((), unsafe { crate::guard::drop_raw_box(ptr.cast::<T>()) });
    }
    let cx = if cx.is_null() {
        unsafe { mcxt_current() }
    } else {
        cx
    };
    let raw = Box::into_raw(Box::new(val));
    let slot = unsafe { register_owned_wrap(cx, raw.cast(), drop_box::<T>) }?;
    Ok((raw, slot))
}
