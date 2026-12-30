//! Zero-cost borrowed boundary view helpers for `extern "C"` entrypoints.
//!
//! Parse raw C pointers and signed counts into lifetime-bound Rust references
//! and slices ONCE at the FFI boundary, preventing null dereferences and
//! signed-to-unsigned wrap UB.

use sift_host::SiftError;

/// Trait for lifetime-bound borrowed Rust views parsed once from a raw C struct
/// pointer at an `extern "C"` entrypoint.
pub trait BorrowedView<'a, Raw: ?Sized>: Sized {
    /// Parses `raw` into a validated borrowed view tied to lifetime `'a`.
    ///
    /// # Safety
    /// `raw` and any nested pointers referenced by it must remain valid for `'a`.
    unsafe fn from_raw(raw: *const Raw) -> Result<Self, SiftError>;
}

#[cold]
#[inline(never)]
fn null_arg_err(what: &'static str) -> SiftError {
    SiftError::invalid(format!("null {what} pointer"))
}

/// Converts a nullable raw const pointer into an optional shared reference.
///
/// # Safety
/// When non-null and aligned, `p` must be initialized and readable for `'a`.
#[inline]
#[cfg_attr(feature = "testing", track_caller)]
pub unsafe fn opt_ref<'a, T>(p: *const T) -> Option<&'a T> {
    if !crate::guard::usable(p, 1) {
        return None;
    }
    // SAFETY: `p` is non-null and aligned; caller upholds initialization and aliasing for `'a`.
    unsafe { p.as_ref() }
}

/// Converts a nullable raw mut pointer into an optional exclusive reference.
///
/// # Safety
/// When non-null and aligned, `p` must be initialized and exclusively
/// accessible for `'a`.
#[inline]
#[cfg_attr(feature = "testing", track_caller)]
pub unsafe fn opt_mut<'a, T>(p: *mut T) -> Option<&'a mut T> {
    if !crate::guard::usable(p, 1) {
        return None;
    }
    // SAFETY: `p` is non-null and aligned; caller upholds initialization and exclusivity for `'a`.
    unsafe { p.as_mut() }
}

/// Converts a nullable `(p, n)` pair with signed `i32` length into an immutable
/// slice, clamping any `n <= 0` to `&[]` to prevent signed-to-unsigned wrap UB.
///
/// # Safety
/// When `n > 0` and `p` is non-null and aligned, `p` must be valid for `n as usize` readable
/// `T` elements for `'a`.
#[inline]
#[cfg_attr(feature = "testing", track_caller)]
pub unsafe fn slice_i32<'a, T>(p: *const T, n: i32) -> &'a [T] {
    let len = usize::try_from(n).unwrap_or(0);
    // SAFETY: `len` is 0 when `n <= 0`; otherwise caller guarantees `p` holds `len` readable `T`.
    unsafe { crate::guard::opt_slice(p, len) }
}

/// Converts a nullable `(p, n)` pair with signed `i32` length into a mutable
/// slice, clamping any `n <= 0` to `&mut []` to prevent signed-to-unsigned wrap UB.
///
/// # Safety
/// When `n > 0` and `p` is non-null and aligned, `p` must be exclusively accessible for `n as usize` initialized
/// `T` elements for `'a`.
#[inline]
#[cfg_attr(feature = "testing", track_caller)]
pub unsafe fn slice_i32_mut<'a, T>(p: *mut T, n: i32) -> &'a mut [T] {
    let len = usize::try_from(n).unwrap_or(0);
    // SAFETY: `len` is 0 when `n <= 0`; otherwise caller guarantees `p` holds `len` writable `T`.
    unsafe { crate::guard::opt_slice_mut(p, len) }
}

/// Converts a required raw const pointer into a shared reference, returning
/// `Err(SiftError::invalid(...))` when `p` is null.
///
/// # Safety
/// When non-null and aligned, `p` must be initialized and readable for `'a`.
#[inline]
pub unsafe fn require_ref<'a, T>(p: *const T, what: &'static str) -> Result<&'a T, SiftError> {
    // SAFETY: caller upholds `opt_ref` contract.
    unsafe { opt_ref(p) }.ok_or_else(|| null_arg_err(what))
}

/// Converts a required raw mut pointer into an exclusive reference, returning
/// `Err(SiftError::invalid(...))` when `p` is null.
///
/// # Safety
/// When non-null and aligned, `p` must be initialized and exclusively
/// accessible for `'a`.
#[inline]
pub unsafe fn require_mut<'a, T>(p: *mut T, what: &'static str) -> Result<&'a mut T, SiftError> {
    // SAFETY: caller upholds `opt_mut` contract.
    unsafe { opt_mut(p) }.ok_or_else(|| null_arg_err(what))
}
