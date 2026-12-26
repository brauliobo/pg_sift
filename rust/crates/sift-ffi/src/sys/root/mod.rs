//! Core root utilities (`extent`, `filter`, `format_ux`, `range`, `span`, `tidbridge`),
//! backend cache management (`cache`), columnar root helpers (`col`), `nan_fold`, `vis_snapkey`,
//! and `zoneoff` FFI bindings.

#[cfg(feature = "host-pg")]
pub mod cache;
#[cfg(feature = "host-pg")]
pub mod col;
pub mod extent;
pub mod filter;
pub mod format_ux;
#[cfg(feature = "host-pg")]
pub mod nan_fold;
pub mod range;
pub mod span;
pub mod tidbridge;
pub mod tidbridge_probe;
#[cfg(feature = "host-pg")]
pub mod vis_snapkey;
#[cfg(feature = "host-pg")]
pub mod zoneoff;

use core::ffi::c_void;
use core::ptr;

pub use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{HostMemCtx, SiftErrBuf};

pub use crate::abi::consts::{SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES};
use crate::c_host::{sift_host_alloc, sift_host_free, sift_host_realloc};
pub use crate::sys::common::SIFT_SB_SHIFT;

pub const SIFT_BLK_SHIFT: u32 = if SIFT_SB_SHIFT < 4 { SIFT_SB_SHIFT } else { 4 };
pub const SIFT_BLK_PAGES: usize = 1usize << SIFT_BLK_SHIFT;

/// Allocates `bytes` (at least 1 byte) in host memory context `cx` (or `CurrentMemoryContext`
/// when null) without ever `longjmp`ing across Rust frames.
///
/// # Safety
/// `cx` must be null or a valid host `MemoryContext`.
#[inline]
pub(crate) unsafe fn host_alloc_in(
    cx: *mut HostMemCtx,
    bytes: usize,
    align: usize,
    zero: bool,
) -> *mut c_void {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_host_alloc` wraps host memory allocation in `SIFT_HOST_TRY` / `SQ_TRY`.
    unsafe { sift_host_alloc(cx, ptr::null_mut(), bytes.max(1), align, zero, &mut eb) }
}

/// Frees a host-allocated pointer (no-op when null).
///
/// # Safety
/// `p` must be null or a live pointer allocated in a host `MemoryContext`.
#[inline]
pub(crate) unsafe fn host_free_ptr(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: caller guarantees `p` was allocated by the host allocator.
        unsafe { sift_host_free(p) };
    }
}

/// Grows `old_ptr` to `new_bytes`.
///
/// When `cx` is null and `old_ptr` is non-null, calls `sift_host_realloc` so
/// PostgreSQL's `repalloc` preserves `GetMemoryChunkContext(old_ptr)` instead of
/// migrating the allocation into a transient `CurrentMemoryContext`.
///
/// # Safety
/// `cx` must be null or a valid host `MemoryContext`; if `old_ptr` is non-null, it must be
/// readable for `old_bytes` bytes and reallocatable/freeable via the host allocator.
pub(crate) unsafe fn host_grow_copy(
    cx: *mut HostMemCtx,
    old_ptr: *mut c_void,
    old_bytes: usize,
    new_bytes: usize,
    align: usize,
) -> *mut c_void {
    if cx.is_null() && !old_ptr.is_null() {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `sift_host_realloc` wraps `repalloc` in `SIFT_HOST_TRY`, keeping
        // the chunk in its owning `MemoryContext`.
        return unsafe { sift_host_realloc(old_ptr, ptr::null_mut(), new_bytes.max(1), &mut eb) };
    }
    // SAFETY: delegates to `host_alloc_in` in `cx`.
    let dst = unsafe { host_alloc_in(cx, new_bytes, align, false) };
    if dst.is_null() {
        return ptr::null_mut();
    }
    if !old_ptr.is_null() {
        let copy_len = old_bytes.min(new_bytes);
        if copy_len > 0 {
            // SAFETY: `old_ptr` and `dst` are disjoint allocations of at least `copy_len` bytes.
            unsafe {
                ptr::copy_nonoverlapping(old_ptr.cast::<u8>(), dst.cast::<u8>(), copy_len);
            }
        }
        // SAFETY: `old_ptr` came from the host allocator.
        unsafe { host_free_ptr(old_ptr) };
    }
    dst
}
