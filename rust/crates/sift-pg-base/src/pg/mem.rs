//! Overflow-safe typed allocation and growth helpers over PostgreSQL `MemoryContext`s.
//!
//! Every byte-size calculation checks `count <= isize::MAX` and uses `checked_mul`
//! so `count * size_of::<T>()` can never wrap silently. Host-backed helpers route
//! through `MCXT_ALLOC_NO_OOM` / `SIFT_HOST_TRY` and return `Result<_, SiftError>`.

use core::mem::{align_of, size_of};

use sift_host::SiftError;

use crate::zero::FromZeros;

use super::error::err_from_buf;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

#[cfg(feature = "host-pg")]
use super::gateway::repalloc_checked;

/// A null allocation context selects the host's current context.
#[inline]
pub fn context_ptr(context: Option<&HostMemCtx>) -> *mut HostMemCtx {
    context.map_or(core::ptr::null_mut(), HostMemCtx::as_ptr)
}

/// Computes `count * size_of::<T>()` with overflow and `isize::MAX` bounds checks.
///
/// Returns `Ok(0)` when `count == 0` or `T` is zero-sized (as long as
/// `count <= isize::MAX as usize`).
#[inline]
pub fn checked_array_bytes<T>(count: usize) -> Result<usize, SiftError> {
    if count > isize::MAX as usize {
        return Err(SiftError::oom("allocation element count exceeds isize::MAX", "Reduce requested element count."));
    }
    count
        .checked_mul(size_of::<T>())
        .filter(|&b| b <= isize::MAX as usize)
        .ok_or_else(|| SiftError::oom("allocation byte size overflow", "Reduce requested element count."))
}

/// Computes a safe grown element capacity at least `min_cap` (doubling `cur_cap`
/// when possible) clamped to `max_cap.min(isize::MAX as usize)`.
#[inline]
pub fn checked_grow_cap(cur_cap: usize, min_cap: usize, max_cap: usize) -> Result<usize, SiftError> {
    let limit = max_cap.min(isize::MAX as usize);
    if min_cap > limit {
        return Err(SiftError::oom("requested capacity exceeds maximum limit", "Reduce requested capacity."));
    }
    let doubled = cur_cap.saturating_mul(2);
    Ok(doubled.max(min_cap).max(1).min(limit))
}

/// Zero-initializes the newly grown tail `old_count..` of `slice`.
#[inline]
pub fn zero_grown_tail<T: FromZeros>(slice: &mut [T], old_count: usize) {
    if let Some(tail) = slice.get_mut(old_count..) {
        tail.fill_with(T::new_zeroed);
    }
}

/// Generic overflow-checked typed allocation core, parameterized by the raw
/// byte allocator `(bytes, align) -> Result<*mut u8, SiftError>`.
#[inline]
pub fn alloc_typed_with<T>(
    count: usize,
    alloc: impl FnOnce(usize, usize) -> Result<*mut u8, SiftError>,
) -> Result<*mut T, SiftError> {
    let bytes = checked_array_bytes::<T>(count)?;
    let ptr = alloc(bytes, align_of::<T>())?;
    Ok(ptr.cast::<T>())
}

/// Refuses, at compile time, a type that plain `palloc` memory (8-byte aligned) cannot hold: use [`alloc_typed_in`].
pub const fn fits_palloc<T>() {
    assert!(align_of::<T>() <= 8, "palloc memory is aligned to 8 bytes: allocate this type with alloc_typed_in");
}

/// Plain `palloc` memory as the values it was allocated for.
pub fn palloc_as<S, T>(memory: *mut S) -> *mut T {
    const { fits_palloc::<T>() };
    memory.cast()
}

/// Allocates `bytes` (at least 1) bytes aligned to `align` in `cx` (or
/// `CurrentMemoryContext` when null) without `ereport(ERROR)`.
///
/// `align` must be `0` (default PG alignment) or a power of two.
#[inline]
pub fn palloc_aligned_in_checked(
    cx: *mut HostMemCtx,
    bytes: usize,
    align: usize,
    zero: bool,
) -> Result<*mut u8, SiftError> {
    if align != 0 && !align.is_power_of_two() {
        return Err(SiftError::invalid("palloc_aligned_checked: alignment must be a power of two"));
    }
    let mut eb = SiftErrBuf::default();
    let sz = bytes.max(1);
    // SAFETY: `sift_host_alloc` uses `MCXT_ALLOC_NO_OOM` and populates `eb` on null return.
    let ptr = unsafe { crate::c::sift_host_alloc(cx, core::ptr::null_mut(), sz, align, zero, &mut eb) };
    if ptr.is_null() {
        return Err(err_from_buf(SiftStatus::ErrOom, &eb));
    }
    Ok(ptr)
}

/// Allocates space for `count` elements of `T` in `cx` (or `CurrentMemoryContext`
/// when null) with `align_of::<T>()` alignment and overflow protection.
#[inline]
pub fn alloc_typed_in<T>(cx: *mut HostMemCtx, count: usize, zero: bool) -> Result<*mut T, SiftError> {
    alloc_typed_with::<T>(count, |bytes, align| palloc_aligned_in_checked(cx, bytes, align, zero))
}

/// Allocates space for `count` elements of `T` in `CurrentMemoryContext` with
/// `align_of::<T>()` alignment and overflow protection.
#[inline]
pub fn alloc_typed<T>(count: usize, zero: bool) -> Result<*mut T, SiftError> {
    alloc_typed_in::<T>(core::ptr::null_mut(), count, zero)
}

/// Allocates space for `values.len().max(1)` elements of `T` in `CurrentMemoryContext`
/// and copies `values` into it.
#[cfg(feature = "host-pg")]
#[inline]
pub fn alloc_slice_current<T: Copy>(values: &[T]) -> Result<*mut T, SiftError> {
    let ptr = alloc_typed::<T>(values.len().max(1), false)?;
    if !values.is_empty() {
        // SAFETY: `alloc_typed` returned an aligned chunk of at least `values.len()` elements.
        unsafe { crate::guard::write_slice(ptr, values) };
    }
    Ok(ptr)
}

/// Reallocates `ptr` to hold `new_count` elements of `T`, or allocates in `CurrentMemoryContext`
/// when `ptr` is null, checking `new_count * size_of::<T>()` for overflow.
///
/// # Safety
/// When non-null, `ptr` must be a live PostgreSQL `palloc`-allocated pointer.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn grow_typed<T>(ptr: *mut T, new_count: usize) -> Result<*mut T, SiftError> {
    let bytes = checked_array_bytes::<T>(new_count)?;
    // SAFETY: the caller upholds the `repalloc_checked` pointer contract.
    unsafe { repalloc_checked(ptr.cast(), bytes) }.map(|out| out.cast())
}
