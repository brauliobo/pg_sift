//! Safe and thin PostgreSQL `MemoryContext` switching and lifecycle helpers.

use core::ffi::{c_char, c_void};

use sift_abi::HostMemCtx;
use sift_host::SiftError;

use super::error::pg_try;
use super::externs::{
    CurrentMemoryContext, MemoryContextDelete, MemoryContextMemAllocated, MemoryContextReset,
    pfree, sift_host_pg_mcxt_create_small, sift_host_pg_mcxt_delete, sift_host_pg_mcxt_reset,
};

/// Returns the backend's active `CurrentMemoryContext` pointer.
///
/// # Safety
/// Must be called on the PostgreSQL backend main thread.
#[inline]
pub(crate) unsafe fn mcxt_current() -> *mut c_void {
    // SAFETY: `CurrentMemoryContext` is a backend-thread-local PG global.
    unsafe { CurrentMemoryContext }
}

/// Switches `CurrentMemoryContext` to `new_cx` and returns the previous context.
///
/// # Safety
/// `new_cx` must be a valid PostgreSQL `MemoryContext` pointer and called on the
/// backend main thread.
#[inline]
pub(crate) unsafe fn mcxt_switch(new_cx: *mut c_void) -> *mut c_void {
    // SAFETY: backend main thread owns `CurrentMemoryContext`.
    unsafe {
        let old = CurrentMemoryContext;
        CurrentMemoryContext = new_cx;
        old
    }
}

/// RAII guard that switches `CurrentMemoryContext` on creation and restores the
/// previous context on `Drop` (even on early return).
#[derive(Debug)]
pub(crate) struct PgMcxtGuard {
    prev: *mut c_void,
}

impl PgMcxtGuard {
    /// Switches to `new_cx`, returning a guard that restores the prior context.
    ///
    /// # Safety
    /// `new_cx` must be a valid PostgreSQL `MemoryContext` pointer, and the guard
    /// must not outlive the prior context.
    #[inline]
    pub(crate) unsafe fn switch(new_cx: *mut c_void) -> Self {
        // SAFETY: caller upholds `mcxt_switch` contract.
        let prev = unsafe { mcxt_switch(new_cx) };
        Self { prev }
    }
}

impl Drop for PgMcxtGuard {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: restores the saved `CurrentMemoryContext` on the same backend thread.
        unsafe {
            CurrentMemoryContext = self.prev;
        }
    }
}

/// Resets `cx` directly when non-null.
///
/// # Safety
/// `cx` must be null or a valid PostgreSQL `MemoryContext` pointer whose reset
/// callbacks cannot `ereport(ERROR)` across Rust frames.
#[inline]
pub(crate) unsafe fn mcxt_reset(cx: *mut c_void) {
    if !cx.is_null() {
        // SAFETY: caller guarantees `cx` is a valid `MemoryContext`.
        unsafe { MemoryContextReset(cx) };
    }
}

/// Deletes `cx` directly when non-null.
///
/// # Safety
/// `cx` must be null or a valid PostgreSQL `MemoryContext` pointer not currently active.
#[inline]
pub(crate) unsafe fn mcxt_delete(cx: *mut c_void) {
    if !cx.is_null() {
        // SAFETY: caller guarantees `cx` is a valid non-current `MemoryContext`.
        unsafe { MemoryContextDelete(cx) };
    }
}

/// Returns total bytes allocated by `cx` (recursing into children if `recurse` is true).
///
/// # Safety
/// `cx` must be null or a valid PostgreSQL `MemoryContext` pointer.
#[inline]
pub(crate) unsafe fn mcxt_allocated(cx: *mut c_void, recurse: bool) -> usize {
    if cx.is_null() {
        0
    } else {
        // SAFETY: caller guarantees `cx` is a valid `MemoryContext`.
        unsafe { MemoryContextMemAllocated(cx, recurse) }
    }
}

/// Calls `pfree(ptr)` when `ptr` is non-null.
///
/// # Safety
/// `ptr` must be null or a valid `palloc`-allocated pointer.
#[inline]
pub(crate) unsafe fn pfree_if_nonnull(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: caller guarantees `ptr` came from `palloc`.
        unsafe { pfree(ptr) };
    }
}

/// Resets `cx` via `SIFT_HOST_TRY`-guarded `sift_host_pg_mcxt_reset`.
///
/// # Safety
/// `cx` must be null or a valid `HostMemCtx`.
#[inline]
pub(crate) unsafe fn host_mcxt_reset(cx: *mut HostMemCtx) -> Result<(), SiftError> {
    if cx.is_null() {
        return Ok(());
    }
    // SAFETY: `sift_host_pg_mcxt_reset` wraps `MemoryContextReset` in `SIFT_HOST_TRY`.
    pg_try(|eb| unsafe { sift_host_pg_mcxt_reset(cx, eb) })
}

/// Deletes `cx` via `SIFT_HOST_TRY`-guarded `sift_host_pg_mcxt_delete`.
///
/// # Safety
/// `cx` must be null or a valid non-current `HostMemCtx`.
#[inline]
pub(crate) unsafe fn host_mcxt_delete(cx: *mut HostMemCtx) -> Result<(), SiftError> {
    if cx.is_null() {
        return Ok(());
    }
    // SAFETY: `sift_host_pg_mcxt_delete` wraps `MemoryContextDelete` in `SIFT_HOST_TRY`.
    pg_try(|eb| unsafe { sift_host_pg_mcxt_delete(cx, eb) })
}

/// Creates a small `AllocSet` child context under `parent` via `SIFT_HOST_TRY`.
///
/// # Safety
/// `parent` must be null or a valid `HostMemCtx`, and `name` must be a valid
/// NUL-terminated static C string.
#[inline]
pub(crate) unsafe fn host_mcxt_create_small(
    parent: *mut HostMemCtx,
    name: *const c_char,
) -> Result<*mut HostMemCtx, SiftError> {
    let mut out: *mut HostMemCtx = core::ptr::null_mut();
    // SAFETY: `sift_host_pg_mcxt_create_small` wraps `AllocSetContextCreate` in `SIFT_HOST_TRY`.
    pg_try(|eb| unsafe { sift_host_pg_mcxt_create_small(parent, name, &mut out, eb) })?;
    Ok(out)
}
