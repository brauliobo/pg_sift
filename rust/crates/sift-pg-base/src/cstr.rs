//! Null-safe C string conversion helpers.

use core::ffi::{CStr, c_char};
use std::borrow::Cow;

/// Reads a nullable NUL-terminated C string pointer as raw bytes (`&[]` if null).
///
/// # Safety
/// When `ptr` is non-null, it must point to a valid NUL-terminated C string readable for `'a`.
#[inline]
pub unsafe fn cstr_bytes<'a>(ptr: *const c_char) -> &'a [u8] {
    if ptr.is_null() {
        return b"";
    }
    // SAFETY: caller guarantees `ptr` is a valid NUL-terminated C string for `'a`.
    unsafe { CStr::from_ptr(ptr) }.to_bytes()
}

/// Borrows a NUL-terminated C string, or `None` when `ptr` is null.
///
/// # Safety
/// When `ptr` is non-null, it must point to a valid NUL-terminated C string readable for `'a`.
#[inline]
pub unsafe fn opt_c_str<'a>(ptr: *const c_char) -> Option<&'a CStr> {
    (!ptr.is_null()).then(|| unsafe { CStr::from_ptr(ptr) })
}

/// Borrows a NUL-terminated C string (`c""` if null).
///
/// # Safety
/// When `ptr` is non-null, it must point to a valid NUL-terminated C string readable for `'a`.
#[inline]
pub unsafe fn c_str<'a>(ptr: *const c_char) -> &'a CStr {
    unsafe { opt_c_str(ptr) }.unwrap_or_default()
}

/// Reads a nullable NUL-terminated C string pointer as raw bytes including the
/// trailing NUL (`b"\0"` if null).
///
/// # Safety
/// When `ptr` is non-null, it must point to a valid NUL-terminated C string readable for `'a`.
#[inline]
pub unsafe fn cstr_bytes_with_nul<'a>(ptr: *const c_char) -> &'a [u8] {
    if ptr.is_null() {
        return b"\0";
    }
    // SAFETY: caller guarantees `ptr` is a valid NUL-terminated C string for `'a`.
    unsafe { CStr::from_ptr(ptr) }.to_bytes_with_nul()
}

/// Reads a nullable NUL-terminated C string pointer as a lossy UTF-8 string (`""` if null).
///
/// # Safety
/// When `ptr` is non-null, it must point to a valid NUL-terminated C string readable for `'a`.
#[inline]
pub unsafe fn cstr_lossy<'a>(ptr: *const c_char) -> Cow<'a, str> {
    if ptr.is_null() {
        return Cow::Borrowed("");
    }
    // SAFETY: caller guarantees `ptr` is a valid NUL-terminated C string for `'a`.
    unsafe { CStr::from_ptr(ptr) }.to_string_lossy()
}

/// Converts `bytes` into an owned [`std::ffi::CString`], replacing any interior
/// NUL byte with ASCII space so untrusted or dynamic strings never panic at the
/// FFI boundary.
/// The string at the start of a fixed array, which ends at its first zero byte.
#[inline]
pub fn from_chars(chars: &[c_char]) -> &core::ffi::CStr {
    // SAFETY: a `c_char` is a byte.
    let bytes = unsafe { crate::guard::opt_slice(chars.as_ptr().cast::<u8>(), chars.len()) };
    core::ffi::CStr::from_bytes_until_nul(bytes).unwrap_or_default()
}
pub fn cstring_lossy(bytes: impl AsRef<[u8]>) -> std::ffi::CString {
    let b = bytes.as_ref();
    if let Ok(cs) = std::ffi::CString::new(b) {
        return cs;
    }
    let mut sanitized = Vec::with_capacity(b.len());
    for &c in b {
        sanitized.push(if c == 0 { b' ' } else { c });
    }
    // SAFETY: every NUL byte was replaced above, so `sanitized` contains no interior NULs.
    unsafe { std::ffi::CString::from_vec_unchecked(sanitized) }
}

/// Copies up to `dst.len().saturating_sub(1)` bytes of `src` into `dst` and
/// writes a trailing NUL byte, returning the number of non-NUL bytes written.
///
/// Returns `0` without writing when `dst` is empty.
#[inline]
pub fn write_cstr_buf(dst: &mut [u8], src: &[u8]) -> usize {
    if dst.is_empty() {
        return 0;
    }
    let copy_len = src.len().min(dst.len() - 1);
    dst[..copy_len].copy_from_slice(&src[..copy_len]);
    dst[copy_len] = 0;
    copy_len
}
