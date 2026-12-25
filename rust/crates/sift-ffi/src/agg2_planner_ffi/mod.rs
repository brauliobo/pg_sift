//! AGG2 live C-ABI cutover modules backed by `sift-planner`, `sift-cost`,
//! `sift-scope-plan`, and `sift-plan-ir`.
//!
//! All PostgreSQL allocations go through `sift_host_alloc`/`sift_host_realloc`/`sift_host_free`
//! (PG_TRY-protected) and any fallible PG callback is control-flow-inverted into thin C shells
//! In `src/host_pg/plan_agg2_shells.c` so zero `siglongjmp` unwinds ever cross a Rust frame.

pub mod col_scope_keys;
pub mod host_spill;
pub mod hybrid_core;
pub mod join_asof;
pub mod join_asof_exec_ffi;
pub mod join_batch_agg_ffi;
pub mod join_grace;
pub mod join_grace_spill;
pub mod join_par;
pub mod join_series;
pub mod join_shape_ffi;
pub mod join_shared_dim_ffi;
pub mod plan_rewrites_ffi;
pub mod plan_tail_ops_ffi;
pub mod s1_star_run;
#[cfg(feature = "host-pg")]
pub mod s1_star_run_exports;
pub mod star_abi;
pub mod star_dense;
pub mod star_exec;
pub mod star_intersect;
pub mod star_probe;
pub mod star_probe_batch;
pub mod star_push;
pub mod star_radix;
pub mod star_row;
pub mod time_bounds_ffi;
pub mod unnest_core;
pub mod unnest_rules;

use core::ffi::c_void;
use core::ptr;
use core::slice;

use sift_abi::HostMemCtx;

use crate::c_host::{sift_host_alloc, sift_host_free, sift_host_realloc};

pub(crate) use crate::guard::{opt_slice as c_slice, opt_slice_mut as c_slice_mut};

/// Safely borrows an optional C array pointer `(ptr, len)` as `Option<&'a [T]>`.
///
/// # Safety
/// When `len > 0` and `!p.is_null()`, `p` must point to `len` readable `T` elements for `'a`.
#[inline]
pub(crate) unsafe fn opt_slice<'a, T>(p: *const T, len: usize) -> Option<&'a [T]> {
    if p.is_null() {
        None
    } else if len == 0 {
        Some(&[])
    } else {
        // SAFETY: caller guarantees `p` holds `len` readable `T` elements for `'a`.
        Some(unsafe { slice::from_raw_parts(p, len) })
    }
}

/// Safely borrows an optional mutable C array pointer `(ptr, len)` as `Option<&'a mut [T]>`.
///
/// # Safety
/// When `len > 0` and `!p.is_null()`, `p` must point to `len` writable `T` elements for `'a`.
#[inline]
pub(crate) unsafe fn opt_slice_mut<'a, T>(p: *mut T, len: usize) -> Option<&'a mut [T]> {
    if p.is_null() {
        None
    } else if len == 0 {
        Some(&mut [])
    } else {
        // SAFETY: caller guarantees `p` holds `len` writable `T` elements for `'a`.
        Some(unsafe { slice::from_raw_parts_mut(p, len) })
    }
}

pub use sift_abi::ffi::CSiftArrayLayout;

/// Reads bit `i` of a nullable bitmap pointer (`null` means all bits set).
///
/// # Safety
/// If `m` is non-null, it must be readable at word `i >> 6`.
#[inline]
pub(crate) unsafe fn bit_at(m: *const u64, i: u32) -> bool {
    if m.is_null() {
        return true;
    }
    // SAFETY: caller guarantees `m` covers word `i >> 6`.
    let w = unsafe { *m.add((i >> 6) as usize) };
    ((w >> (i & 63)) & 1) != 0
}

/// Allocates `bytes` (at least 1) in `cx` (`null` = `CurrentMemoryContext`) without `longjmp`.
///
/// # Safety
/// `cx` must be null or a valid PostgreSQL `MemoryContext`.
#[inline]
#[allow(dead_code)]
pub(crate) unsafe fn host_alloc_in(cx: *mut HostMemCtx, bytes: usize, zero: bool) -> *mut c_void {
    // SAFETY: `sift_host_alloc` wraps `MemoryContextAlloc` in `SIFT_HOST_TRY` and accepts null `err`.
    unsafe { sift_host_alloc(cx, ptr::null_mut(), bytes.max(1), 8, zero, ptr::null_mut()) }
}

/// Reallocates a host pointer to `new_bytes` (at least 1) without `longjmp`.
///
/// # Safety
/// `p` must be a live host allocation from `palloc` / `sift_host_alloc`.
#[inline]
#[allow(dead_code)]
pub(crate) unsafe fn host_realloc_ptr(p: *mut c_void, new_bytes: usize) -> *mut c_void {
    // SAFETY: `sift_host_realloc` wraps `repalloc` in `SIFT_HOST_TRY` and accepts null `err`.
    unsafe { sift_host_realloc(p, ptr::null_mut(), new_bytes.max(1), ptr::null_mut()) }
}

/// Frees a host-allocated pointer (no-op when null).
///
/// # Safety
/// `p` must be null or a live host allocation.
#[inline]
#[allow(dead_code)]
pub(crate) unsafe fn host_free_ptr(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: caller guarantees `p` is a live host allocation.
        unsafe { sift_host_free(p) };
    }
}
