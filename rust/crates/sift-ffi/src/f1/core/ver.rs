//! Thin C-ABI FFI shims for Format 1 version vector codecs (`src/col/f1/ver.h`),
//! delegating encoding/decoding to `#![forbid(unsafe_code)]` `sift_f1_store::ver_xstamp`.

use core::ffi::c_void;
use core::slice;

use sift_f1_store::ver_xstamp::{cver_decode, cver_encode};

use crate::am_table_ffi::host_helpers::si_append;

/// Encodes `v[0..n]` (`n >= 1`) as a Format 1 version vector into `out` (`StringInfo`).
///
/// # Safety
/// `v` must be readable for `n` `u32` elements; `out` must be a valid initialized `StringInfo`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cver_encode(v: *const u32, n: u32, out: *mut c_void) {
    if v.is_null() || out.is_null() || n == 0 {
        return;
    }
    // SAFETY: caller guarantees `v` has `n` readable elements.
    let vals = unsafe { slice::from_raw_parts(v, n as usize) };
    let buf = cver_encode(vals);
    // SAFETY: `out` is a valid `StringInfo`.
    let _ = unsafe { si_append(out, &buf) };
}

/// Decodes a Format 1 version vector of exact length `len` into `out[0..n]`.
///
/// # Safety
/// `p` must be readable for `len` bytes; `out` must be writable for `n` `u32` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cver_decode(p: *const u8, len: usize, n: u32, out: *mut u32) -> bool {
    if p.is_null() || out.is_null() || len < 5 || n == 0 {
        return false;
    }
    // SAFETY: caller guarantees `p[..len]` readable and `out[..n]` writable.
    let (raw, dst) = unsafe {
        (
            slice::from_raw_parts(p, len),
            slice::from_raw_parts_mut(out, n as usize),
        )
    };
    cver_decode(raw, dst)
}
