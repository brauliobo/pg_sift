//! Live C-ABI cutover for `src/col/{granule,skip}/**` and
//! `src/col/f2/{part,tid,l0,del,uniq,rowbuf,gbuf,build}/**`.
//!
//! Backed by `sift-granule`, `sift-f2-part`, `sift-f2-l0`, `sift-codec`, and
//! `sift-simd`. Zero `longjmp` ever crosses a Rust frame; all host/arena
//! Throwing operations return `SiftStatus` + `SiftErrBuf`.

pub mod bl_pg;
pub mod build_ffi;
pub mod del_ops_ffi;
pub mod delvec_ffi;
pub mod du_pg;
pub mod f2_part_ffi;
pub mod f2d_rust_hooks;
pub mod f2d_rust_hooks_b;
pub mod f2d_rust_hooks_c;
pub mod f2d_rust_hooks_d;
pub mod f2d_rust_hooks_e;
pub mod f2d_rust_hooks_f;
pub mod gbuf_ffi;
pub mod granule_abi;
pub mod granule_dec_ffi;
pub mod granule_enc_ffi;
pub mod granule_enc_str_ffi;
pub mod granule_filter_ffi;
pub mod granule_part_ffi;
pub mod granule_str_simd_ffi;
pub mod granule_vec_ffi;
pub mod l0_ffi;
pub mod p1_codecs_ffi;
pub mod proj_ffi;
pub mod proj_scan_ffi;
pub mod rowbuf_ffi;
pub mod scan_ffi;
pub mod stage_slice_ffi;
pub mod stream_aux_ffi;
pub mod uniq_ffi;

use core::ffi::c_void;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2d_storage_ffi::granule_abi::{
    sift_f2d_scope_alloc, sift_f2d_scope_alloc_huge, sift_f2d_scope_free,
};

pub const MAX_ALLOC_SIZE: usize = 0x3FFF_FFFF;

#[inline]
pub(crate) fn maxalign(n: usize) -> usize {
    (n + 7) & !7
}

#[inline]
pub(crate) fn maxalign_u64(n: u64) -> u64 {
    (n + 7) & !7
}

#[inline]
pub(crate) fn range_within(off: u64, len: u64, total: u64) -> bool {
    off <= total && len <= total - off
}

#[inline]
pub(crate) fn corrupt_err(msg: impl Into<String>) -> SiftError {
    SiftError::CorruptIndex {
        msg: msg.into(),
        detail: String::new(),
    }
}

#[inline]
pub(crate) fn limit_err(msg: impl Into<String>, hint: impl Into<String>) -> SiftError {
    SiftError::Limit {
        msg: msg.into(),
        detail: String::new(),
        hint: hint.into(),
    }
}

#[inline]
pub(crate) fn invalid_err(msg: impl Into<String>) -> SiftError {
    SiftError::InvalidParam { msg: msg.into() }
}

#[inline]
pub(crate) fn unsupported_err(msg: impl Into<String>, hint: impl Into<String>) -> SiftError {
    SiftError::Unsupported {
        msg: msg.into(),
        detail: String::new(),
        hint: hint.into(),
    }
}

#[inline]
pub(crate) fn err_from_buf(st: SiftStatus, eb: &SiftErrBuf) -> SiftError {
    crate::guard::err_from_buf(st, eb)
}

#[inline]
pub(crate) fn status_from_eb(eb: &SiftErrBuf, fallback: SiftStatus) -> SiftStatus {
    if eb.status != 0 {
        SiftStatus::from_u32(eb.status)
    } else {
        fallback
    }
}

#[inline]
pub(crate) fn scope_alloc(bytes: usize, zero: bool) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_f2d_scope_alloc` is arena-safe and never longjmps.
    let p = unsafe { sift_f2d_scope_alloc(bytes.max(1), zero, &mut eb) };
    if p.is_null() {
        return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
    }
    Ok(p)
}

#[inline]
pub(crate) fn mcxt_alloc(
    cx: *mut c_void,
    bytes: usize,
    zero: bool,
) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_host_alloc` runs under `SIFT_HOST_TRY` and populates `eb` on failure.
    let p = unsafe {
        crate::c_host::sift_host_alloc(cx.cast(), core::ptr::null_mut(), bytes, 0, zero, &mut eb)
    };
    if p.is_null() {
        return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
    }
    Ok(p)
}

#[inline]
pub(crate) unsafe fn host_realloc(
    ptr: *mut c_void,
    bytes: usize,
) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: caller guarantees `ptr` was allocated by PG `palloc`; `sift_host_realloc` uses `SIFT_HOST_TRY`.
    let q = unsafe { crate::c_host::sift_host_realloc(ptr, core::ptr::null_mut(), bytes, &mut eb) };
    if q.is_null() {
        return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
    }
    Ok(q)
}

#[inline]
pub(crate) fn scope_alloc_huge(bytes: usize) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_f2d_scope_alloc_huge` is arena-safe and never longjmps.
    let p = unsafe { sift_f2d_scope_alloc_huge(bytes.max(1), &mut eb) };
    if p.is_null() {
        return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
    }
    Ok(p)
}

#[inline]
pub(crate) unsafe fn scope_free(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: caller passes a pointer allocated by `scope_alloc` / `sift_alloc`.
        unsafe { sift_f2d_scope_free(ptr) };
    }
}

/// Maps IEEE 754 `f64` to its order-preserving signed `i64` key (`sift_col_f8_key`).
#[inline]
pub(crate) fn col_f8_key(f: f64) -> i64 {
    let b = if f.is_nan() {
        0x7FF8_0000_0000_0000u64
    } else {
        f.to_bits()
    };
    let mask = (((b as i64) >> 63) as u64) >> 1;
    (b ^ mask) as i64
}

/// Allocates a slice of `len` elements via `scope_alloc`.
#[inline]
pub(crate) fn scope_alloc_t<T>(len: usize, zero: bool) -> Result<*mut T, SiftError> {
    let bytes = len
        .checked_mul(core::mem::size_of::<T>())
        .ok_or_else(|| limit_err("allocation size overflow", ""))?;
    scope_alloc(bytes, zero).map(|p| p.cast::<T>())
}

/// Null-safe conversion from raw C pointer + length to an immutable Rust slice.
///
/// # Safety
/// If `ptr` is non-null and `len > 0`, `ptr` must be properly aligned and valid
/// for reads of `len` elements of `T` for `'a`.
#[inline]
pub(crate) unsafe fn raw_slice<'a, T>(ptr: *const T, len: usize) -> &'a [T] {
    if ptr.is_null() || len == 0 {
        &[]
    } else {
        // SAFETY: caller upholds non-null alignment and readability for `len` items.
        unsafe { core::slice::from_raw_parts(ptr, len) }
    }
}

/// Null-safe conversion from raw C pointer + length to a mutable Rust slice.
///
/// # Safety
/// If `ptr` is non-null and `len > 0`, `ptr` must be properly aligned and valid
/// for exclusive reads/writes of `len` elements of `T` for `'a`.
#[inline]
pub(crate) unsafe fn raw_slice_mut<'a, T>(ptr: *mut T, len: usize) -> &'a mut [T] {
    if ptr.is_null() || len == 0 {
        &mut []
    } else {
        // SAFETY: caller upholds non-null alignment and exclusivity for `len` items.
        unsafe { core::slice::from_raw_parts_mut(ptr, len) }
    }
}

/// Null-safe optional conversion from raw C pointer + length to `Option<&[T]>`.
///
/// # Safety
/// If `ptr` is non-null and `len > 0`, `ptr` must be aligned and readable for `len` items.
#[inline]
pub(crate) unsafe fn opt_raw_slice<'a, T>(ptr: *const T, len: usize) -> Option<&'a [T]> {
    if ptr.is_null() {
        None
    } else {
        // SAFETY: caller upholds non-null alignment and readability for `len` items.
        Some(unsafe { raw_slice(ptr, len) })
    }
}

/// Null-safe write to a C output pointer.
///
/// # Safety
/// If `out` is non-null, it must be properly aligned and valid for a write of `T`.
#[inline]
pub(crate) unsafe fn write_opt<T>(out: *mut T, val: T) {
    // SAFETY: caller upholds non-null validity and alignment for `out`.
    if let Some(p) = unsafe { out.as_mut() } {
        *p = val;
    }
}
