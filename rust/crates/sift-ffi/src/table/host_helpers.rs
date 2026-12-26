//! Shared host allocation, `StringInfo`, limit, and C-string helpers for `am_table_ffi`.

use crate::guard::opt_slice;
use crate::guard::opt_slice_mut;
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use sift_abi::bytes::u64_at;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::c_host::{
    sift_host_alloc, sift_host_free, sift_host_limit_get, sift_host_realloc,
    sift_host_stringinfo_append, sift_host_stringinfo_len, sift_host_stringinfo_reset,
};

/// Allocates `bytes` (aligned to `align`, optionally zeroed) in `cx` (or `CurrentMemoryContext`).
///
/// # Safety
/// `cx` must be null or a valid host `MemoryContext`.
#[inline]
pub unsafe fn host_alloc(
    cx: *mut HostMemCtx,
    bytes: usize,
    align: usize,
    zero: bool,
) -> *mut c_void {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_host_alloc` wraps host memory allocation in `SIFT_HOST_TRY` / `SQ_TRY`.
    unsafe { sift_host_alloc(cx, ptr::null_mut(), bytes.max(1), align, zero, &mut eb) }
}

/// Reallocates `ptr` to `new_bytes` in its owning host `MemoryContext`.
///
/// # Safety
/// `ptr` must have been allocated by `sift_host_alloc` / `palloc` and remain live.
#[inline]
pub unsafe fn host_realloc(ptr_in: *mut c_void, new_bytes: usize) -> *mut c_void {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_host_realloc` wraps `repalloc` in `SIFT_HOST_TRY` / `SQ_TRY`.
    unsafe { sift_host_realloc(ptr_in, ptr::null_mut(), new_bytes.max(1), &mut eb) }
}

/// Frees a host-allocated pointer (no-op if null).
///
/// # Safety
/// `ptr_in` must be null or allocated by `sift_host_alloc` / `palloc`.
#[inline]
pub unsafe fn host_free(ptr_in: *mut c_void) {
    if !ptr_in.is_null() {
        // SAFETY: caller guarantees `ptr_in` came from host allocator.
        unsafe { sift_host_free(ptr_in) };
    }
}

/// Duplicates a byte slice as a NUL-terminated C string in `cx` (`null` -> `CurrentMemoryContext`).
///
/// # Safety
/// `cx` must be null or a valid host `MemoryContext`.
pub unsafe fn host_strdup_bytes(cx: *mut HostMemCtx, bytes: &[u8]) -> *mut c_char {
    // SAFETY: `cx` is valid per caller contract.
    let p = unsafe { host_alloc(cx, bytes.len() + 1, 1, false) }.cast::<u8>();
    if p.is_null() {
        return ptr::null_mut();
    }
    if !bytes.is_empty() {
        // SAFETY: `p` has `bytes.len() + 1` writable bytes, disjoint from `bytes`.
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len()) };
    }
    // SAFETY: index `bytes.len()` is within allocated capacity.
    unsafe { *p.add(bytes.len()) = 0 };
    p.cast::<c_char>()
}

/// Appends `data` to a host `StringInfo`.
///
/// # Safety
/// `si` must be null or point to a valid initialized host `StringInfoData`.
#[inline]
pub unsafe fn si_append(si: *mut c_void, data: &[u8]) -> SiftStatus {
    if si.is_null() || data.is_empty() {
        return SiftStatus::Ok;
    }
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `si` is a valid `StringInfo` and `data` is readable for `data.len()` bytes.
    unsafe { sift_host_stringinfo_append(si, data.as_ptr(), data.len(), &mut eb) }
}

/// Appends zero padding bytes to `si` so that `(si_len - start) % align == 0`.
///
/// # Safety
/// `si` must be a valid initialized host `StringInfoData`; `align` must be `<= 16` and non-zero.
#[inline]
pub unsafe fn si_pad(si: *mut c_void, start: i32, align: usize) {
    // SAFETY: `si` is a valid `StringInfo`.
    let len = unsafe { sift_host_stringinfo_len(si) };
    let used = (len - start).max(0) as usize;
    let rem = used % align;
    if rem != 0 {
        let zeros = [0u8; 16];
        let need = align - rem;
        // SAFETY: `need <= align <= 16`.
        let _ = unsafe { si_append(si, &zeros[..need]) };
    }
}

/// Resets a host `StringInfo` length to 0.
///
/// # Safety
/// `si` must be null or point to a valid initialized host `StringInfoData`.
#[inline]
pub unsafe fn si_reset(si: *mut c_void) {
    // SAFETY: `si` is null or valid `StringInfo`.
    unsafe { sift_host_stringinfo_reset(si) };
}

/// Returns the current byte length of a host `StringInfo`.
///
/// # Safety
/// `si` must be null or point to a valid initialized host `StringInfoData`.
#[inline]
pub unsafe fn si_len(si: *const c_void) -> i32 {
    // SAFETY: `si` is null or valid `StringInfo`.
    unsafe { sift_host_stringinfo_len(si) }
}

/// Reads an effective limit override (honoring `sift.test_limits` in `SIFT_TESTING` builds).
#[inline]
pub fn host_limit(name: &CStr, default_val: i64) -> i64 {
    // SAFETY: `name` is a valid NUL-terminated static C string.
    unsafe { sift_host_limit_get(name.as_ptr(), default_val) }
}

/// Writes an error message into an optional `SiftErrBuf`.
///
/// # Safety
/// `err` must be null or a valid writable `*mut SiftErrBuf`.
#[inline]
pub unsafe fn write_err(err: *mut SiftErrBuf, st: SiftStatus, msg: &str, detail: &str, hint: &str) {
    // SAFETY: caller guarantees `err` is null or valid writable `SiftErrBuf`.
    if let Some(eb) = unsafe { err.as_mut() } {
        eb.set(st, msg, detail, hint);
    }
}

/// Borrows a C string as `&[u8]` (empty slice when null).
///
/// # Safety
/// If non-null, `p` must point to a valid NUL-terminated C string.
#[inline]
pub unsafe fn cstr_bytes<'a>(p: *const c_char) -> &'a [u8] {
    if p.is_null() {
        return &[];
    }
    // SAFETY: caller guarantees `p` is NUL-terminated.
    unsafe { CStr::from_ptr(p) }.to_bytes()
}

/// Borrows `p` as `&[T]` (empty slice when null or `n == 0`).
///
/// # Safety
/// When `n > 0`, `p` must be non-null, aligned, and readable for `n` elements of `T`.
#[inline]
pub unsafe fn slice_or_empty<'a, T>(p: *const T, n: usize) -> &'a [T] {
    {
        // SAFETY: caller guarantees `p` is valid for `n` elements.
        unsafe { opt_slice(p, n) }
    }
}

/// Reads a little-endian `i64` from `b[off..off + 8]`.
#[inline]
pub fn le_i64(b: &[u8], off: usize) -> i64 {
    u64_at(b, off) as i64
}

/// Borrows `p` as `&mut [T]` (empty slice when null or `n == 0`).
///
/// # Safety
/// When `n > 0`, `p` must be non-null, aligned, and writable for `n` elements of `T`.
#[inline]
pub unsafe fn slice_mut_or_empty<'a, T>(p: *mut T, n: usize) -> &'a mut [T] {
    {
        // SAFETY: caller guarantees `p` is valid for `n` writable elements.
        unsafe { opt_slice_mut(p, n) }
    }
}
