//! Format 2.0–2.5 C-ABI FFI cutover modules (`sift-f2-wire`, `sift-f2-tier`,
//! `sift-f2-cube`).

pub(crate) use sift_abi::pg::PG_MAX_ALLOC_SIZE;
pub mod aux_budget;
#[cfg(feature = "host-pg")]
pub mod col_delta;
pub mod cube;
pub mod cube_fit;
pub mod daymask;
pub mod key_enc;
pub mod key_marks;
pub mod key_plan;
pub mod key_plan_probe;
pub mod lazy;
pub mod mstats;
pub mod mstats_build;
pub mod stats;
#[cfg(feature = "host-pg")]
pub mod store;
pub mod tier;
pub mod tier_obj;
pub mod tier_obj_parse;
pub mod ttl;
pub mod ux;

use core::ffi::c_void;
use core::ptr;

use sift_abi::SiftErrBuf;

use crate::c_host::{sift_host_alloc, sift_host_free, sift_host_realloc};

/// Allocates `bytes` (at least 1) in `CurrentMemoryContext` via `sift_host_alloc`.
pub(crate) unsafe fn host_palloc(bytes: usize, zero: bool) -> *mut u8 {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_host_alloc` wraps PG/SQLite allocation without longjmp.
    unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            bytes.max(1),
            8,
            zero,
            &mut eb,
        )
        .cast::<u8>()
    }
}

/// Allocates `bytes` in `CurrentMemoryContext` and copies `src` into it.
pub(crate) unsafe fn host_palloc_copy(src: &[u8]) -> *mut u8 {
    // SAFETY: delegates to `host_palloc` and copies `src.len()` bytes.
    let out = unsafe { host_palloc(src.len(), false) };
    if out.is_null() {
        return ptr::null_mut();
    }
    if !src.is_empty() {
        // SAFETY: `out` has at least `src.len()` writable bytes and is disjoint from `src`.
        unsafe {
            ptr::copy_nonoverlapping(src.as_ptr(), out, src.len());
        }
    }
    out
}

/// Reallocates `ptr` in `CurrentMemoryContext` via `sift_host_realloc`.
pub(crate) unsafe fn host_repalloc(ptr_arg: *mut c_void, new_bytes: usize) -> *mut u8 {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `ptr_arg` was allocated by `sift_host_alloc` / `palloc`.
    unsafe { sift_host_realloc(ptr_arg, ptr::null_mut(), new_bytes.max(1), &mut eb).cast::<u8>() }
}

/// Frees `ptr` previously allocated in the host context.
pub(crate) unsafe fn host_pfree(ptr_arg: *mut c_void) {
    if !ptr_arg.is_null() {
        // SAFETY: `ptr_arg` is a non-null host allocation.
        unsafe { sift_host_free(ptr_arg) };
    }
}

/// Allocates a `Copy` slice in `CurrentMemoryContext` and copies `items` into it.
pub(crate) unsafe fn host_palloc_slice<T: Copy>(items: &[T]) -> *mut T {
    if items.is_empty() {
        return ptr::null_mut();
    }
    let bytes = core::mem::size_of_val(items);
    // SAFETY: allocates `bytes` in `CurrentMemoryContext`.
    let out = unsafe { host_palloc(bytes, false) }.cast::<T>();
    if out.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `out` has capacity for `items.len()` values of `T`.
    unsafe {
        ptr::copy_nonoverlapping(items.as_ptr(), out, items.len());
    }
    out
}

/// Collects `n` `(ptr, len)` C byte-blob inputs into Rust slices, rejecting null/short blobs.
pub(crate) unsafe fn collect_c_blobs<'a>(
    blobs: *const *const c_void,
    lens: *const u64,
    n: i32,
    min_len: usize,
) -> Option<Vec<&'a [u8]>> {
    if n <= 0 || blobs.is_null() || lens.is_null() {
        return None;
    }
    let count = n as usize;
    let mut slices = Vec::with_capacity(count);
    for i in 0..count {
        // SAFETY: `blobs` and `lens` hold `count` entries.
        let (p, l) = unsafe { (*blobs.add(i), *lens.add(i)) };
        if p.is_null() || (l as usize) < min_len {
            return None;
        }
        // SAFETY: `p` is readable for `l` bytes.
        slices.push(unsafe { core::slice::from_raw_parts(p.cast::<u8>(), l as usize) });
    }
    Some(slices)
}
