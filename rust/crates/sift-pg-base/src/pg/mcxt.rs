use super::error::pg_try;
use super::externs::{
    CurrentMemoryContext, MemoryContextDelete, MemoryContextMemAllocated, MemoryContextReset,
    pfree, sift_host_pg_mcxt_create_small, sift_host_pg_mcxt_delete, sift_host_pg_mcxt_reset,
};
use core::ffi::{c_char, c_void};
use sift_abi::HostMemCtx;
use sift_host::SiftError;
#[inline]
pub unsafe fn mcxt_current() -> *mut HostMemCtx {
    unsafe { CurrentMemoryContext }
}
#[inline]
pub unsafe fn mcxt_switch(new_cx: *mut HostMemCtx) -> *mut HostMemCtx {
    unsafe {
        let old = CurrentMemoryContext;
        CurrentMemoryContext = new_cx;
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
        unsafe { CurrentMemoryContext = self.prev };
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
pub unsafe fn pfree_if_nonnull(ptr: *mut c_void) {
    if !ptr.is_null() {
        unsafe { pfree(ptr) };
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
pub unsafe fn host_mcxt_create_small(
    parent: *mut HostMemCtx,
    name: *const c_char,
) -> Result<*mut HostMemCtx, SiftError> {
    let mut out: *mut HostMemCtx = core::ptr::null_mut();
    pg_try(|eb| unsafe { sift_host_pg_mcxt_create_small(parent, name, &mut out, eb) })?;
    Ok(out)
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
