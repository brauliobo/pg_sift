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

/// Reallocates `ptr` to `new_bytes` (at least 1) inside `SIFT_HOST_TRY`, returning
/// `Err(SiftError)` instead of `ereport(ERROR)` on failure.
///
/// If `ptr` is null, allocates a fresh chunk in `CurrentMemoryContext`.
///
/// # Safety
/// When non-null, `ptr` must be a live PostgreSQL `palloc`-allocated pointer.
#[inline]
pub unsafe fn repalloc_checked(ptr: *mut u8, new_bytes: usize) -> Result<*mut u8, SiftError> {
    if ptr.is_null() {
        return alloc_typed(new_bytes, false);
    }
    let mut eb = SiftErrBuf::default();
    let sz = new_bytes.max(1);
    // SAFETY: `sift_host_realloc` wraps `repalloc` in `SIFT_HOST_TRY` and populates `eb` on error.
    let out = unsafe { crate::c::sift_host_realloc(ptr, core::ptr::null_mut(), sz, &mut eb) };
    if out.is_null() {
        return Err(err_from_buf(SiftStatus::ErrOom, &eb));
    }
    Ok(out)
}

/// Reallocates `ptr` to hold `new_count` elements of `T`, or allocates in `CurrentMemoryContext`
/// when `ptr` is null, checking `new_count * size_of::<T>()` for overflow.
///
/// # Safety
/// When non-null, `ptr` must be a live PostgreSQL `palloc`-allocated pointer.
#[inline]
pub unsafe fn grow_typed<T>(ptr: *mut T, new_count: usize) -> Result<*mut T, SiftError> {
    let bytes = checked_array_bytes::<T>(new_count)?;
    // SAFETY: the caller upholds the `repalloc_checked` pointer contract.
    unsafe { repalloc_checked(ptr.cast(), bytes) }.map(|out| out.cast())
}

use core::{
    marker::PhantomData,
    mem::ManuallyDrop,
    ops::{Deref, DerefMut},
    ptr::{self, NonNull},
};
/// Owner of one initialized palloc chunk that cannot outlive its context.
///
/// Drop runs the destructor of `T` and frees the chunk. When PostgreSQL jumps over the owner the
/// chunk stays valid until its context is reset, so nothing dangles. For memory that should live as
/// long as the context, use `McxtOps::alloc` and its slice forms. A borrow of the owner ends with
/// the owner, not with the context:
///
/// ```compile_fail,E0515
/// use sift_pg_base::pg::{McxtOps, McxtRef};
/// fn keep<'cx>(cx: McxtRef<'cx>) -> &'cx mut [u32] {
///     let mut owned = cx.copy_slice(&[1, 2]).unwrap();
///     &mut *owned
/// }
/// ```
///
/// ```no_run
/// use sift_pg_base::pg::{McxtOps, McxtRef};
/// fn keep<'cx>(cx: McxtRef<'cx>) -> &'cx mut [u32] {
///     cx.alloc_slice(&[1, 2]).unwrap()
/// }
/// ```
#[derive(Debug)]
pub struct PgBox<'a, T: ?Sized> {
    pub(super) ptr: NonNull<T>,
    pub(super) context: PhantomData<&'a HostMemCtx>,
    pub(super) owned: PhantomData<T>,
}

pub type PgSlice<'a, T> = PgBox<'a, [T]>;

impl<'a, T: ?Sized> PgBox<'a, T> {
    /// Takes over a palloc chunk, or returns `None` when `ptr` is null.
    ///
    /// # Safety
    /// A non-null `ptr` must be the start of a live palloc chunk that holds an initialized `T`, has
    /// no other owner or live borrow, and belongs to a context that is not reset for `'a`.
    #[inline]
    pub unsafe fn from_raw(ptr: *mut T) -> Option<Self> {
        NonNull::new(ptr).map(|ptr| Self { ptr, context: PhantomData, owned: PhantomData })
    }

    #[inline]
    pub fn into_raw(self) -> *mut T {
        ManuallyDrop::new(self).ptr.as_ptr()
    }

    /// Hands the chunk to its context, which frees it on reset without running a destructor.
    #[inline]
    pub fn leak(self) -> &'a mut T {
        // SAFETY: ownership ends here, so this is the only reference for the context's lifetime.
        unsafe { &mut *self.into_raw() }
    }
}

impl<T: ?Sized> Deref for PgBox<'_, T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        // SAFETY: the initialized allocation lives until this owner drops.
        unsafe { self.ptr.as_ref() }
    }
}

impl<T: ?Sized> DerefMut for PgBox<'_, T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: this is the sole owner and is exclusively borrowed.
        unsafe { self.ptr.as_mut() }
    }
}

impl<T: ?Sized> Drop for PgBox<'_, T> {
    fn drop(&mut self) {
        // SAFETY: the context outlives this uniquely owned host allocation.
        unsafe {
            ptr::drop_in_place(self.ptr.as_ptr());
            crate::c::sift_host_free(self.ptr.as_ptr().cast::<u8>());
        }
    }
}
