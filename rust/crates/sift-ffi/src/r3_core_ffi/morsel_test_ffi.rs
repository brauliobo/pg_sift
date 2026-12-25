//! Thin C-ABI FFI shim for `src/core/par/morsel_test.c`, backed by `#![forbid(unsafe_code)]`
//! `sift_shm::morsel_test_ops`.

use core::ffi::c_int;

use sift_shm::morsel_test_ops::{
    check_lane_runs, claim_ok, fill_zipf_part_sizes, flat_start, lane_work_sum,
};

use crate::guard::{opt_slice, opt_slice_mut};

/// # Safety
/// `sizes` must hold `parts` writable `u32` elements.
pub unsafe extern "C" fn sift_rs_morsel_test_part_sizes(
    sizes: *mut u32,
    parts: u32,
    granules: u32,
    seed: u64,
) -> u32 {
    // SAFETY: caller provides `parts` writable elements.
    let sl = unsafe { opt_slice_mut(sizes, parts as usize) };
    fill_zipf_part_sizes(sl, granules, seed);
    sl.iter().copied().sum()
}

/// # Safety
/// `sizes` must hold `parts` readable `u32` elements.
pub unsafe extern "C" fn sift_rs_morsel_test_flat_start(
    sizes: *const u32,
    parts: u32,
    part: u32,
) -> u32 {
    // SAFETY: caller provides `parts` readable elements.
    flat_start(unsafe { opt_slice(sizes, parts as usize) }, part)
}

/// # Safety
/// `sizes` must hold `parts` readable `u32` elements.
pub unsafe extern "C" fn sift_rs_morsel_test_claim_ok(
    sizes: *const u32,
    parts: u32,
    total: u32,
    participants: u32,
    weighted: bool,
    part: u32,
    first: u32,
    n: u32,
    flat: u32,
) -> bool {
    // SAFETY: caller provides `parts` readable elements.
    claim_ok(
        unsafe { opt_slice(sizes, parts as usize) },
        total,
        participants,
        weighted,
        part,
        first,
        n,
        flat,
    )
}

/// # Safety
/// Output pointers must be valid when non-null.
pub unsafe extern "C" fn sift_rs_morsel_test_check_lanes(
    first_out: *mut u32,
    last_out: *mut u32,
) -> bool {
    match check_lane_runs() {
        Ok(()) => true,
        Err((first, last)) => {
            // SAFETY: caller provides writable stack pointers.
            unsafe {
                if let Some(p) = first_out.as_mut() {
                    *p = first;
                }
                if let Some(p) = last_out.as_mut() {
                    *p = last;
                }
            }
            false
        }
    }
}

/// # Safety
/// Slice pointers must cover `n_parts` elements.
pub unsafe extern "C" fn sift_rs_morsel_test_lane_work(
    part_starts: *const u32,
    sizes: *const u32,
    weights: *const u64,
    n_parts: u32,
    lo: u32,
    hi: u32,
) -> u64 {
    let n = n_parts as usize;
    // SAFETY: caller provides slices of length `n_parts`.
    let (ps, sz, wt) = unsafe {
        (
            opt_slice(part_starts, n),
            opt_slice(sizes, n),
            opt_slice(weights, n),
        )
    };
    lane_work_sum(ps, sz, wt, lo, hi)
}

/// Helper for `agg/vexpr/test.c`: formats signed 128-bit integer with decimal scale into `buf`.
///
/// # Safety
/// `buf` must hold `cap` writable bytes.
pub unsafe extern "C" fn sift_rs_vexpr_test_fmt_i128(
    lo: u64,
    hi: i64,
    scale: c_int,
    buf: *mut core::ffi::c_char,
    cap: usize,
) {
    let v: i128 = ((hi as i128) << 64) | (lo as u128 as i128);
    let neg = v < 0;
    let mut u = v.unsigned_abs();
    let sc = scale.max(0) as usize;
    let mut digits = Vec::with_capacity(48);
    loop {
        digits.push(b'0' + (u % 10) as u8);
        u /= 10;
        if u == 0 {
            break;
        }
    }
    while digits.len() <= sc {
        digits.push(b'0');
    }
    let mut out = String::with_capacity(digits.len() + 2);
    if neg {
        out.push('-');
    }
    for i in (0..digits.len()).rev() {
        out.push(digits[i] as char);
        if i == sc && sc > 0 {
            out.push('.');
        }
    }
    // SAFETY: `buf` is writable for `cap` bytes.
    let dst = unsafe { opt_slice_mut(buf, cap) };
    let _ = super::copy_cstr(dst, &out);
}

/// Parses an ASCII decimal integer into `(lo, hi)` of `i128` (`agg/vexpr/test.c`).
///
/// # Safety
/// `s` must be a valid NUL-terminated C string; `lo_out` and `hi_out` writable.
pub unsafe extern "C" fn sift_rs_vexpr_test_parse_i128(
    s: *const core::ffi::c_char,
    lo_out: *mut u64,
    hi_out: *mut i64,
) {
    // SAFETY: caller provides a valid C string.
    let text = unsafe { super::cstr_or_empty(s) };
    let bytes = text.as_bytes();
    let neg = bytes.first() == Some(&b'-');
    let mut v = 0u128;
    for &b in &bytes[usize::from(neg)..] {
        if !b.is_ascii_digit() {
            break;
        }
        v = v.wrapping_mul(10).wrapping_add(u128::from(b - b'0'));
    }
    let res = if neg {
        (v as i128).wrapping_neg()
    } else {
        v as i128
    };
    // SAFETY: caller provides writable output pointers.
    unsafe {
        if let Some(p) = lo_out.as_mut() {
            *p = res as u64;
        }
        if let Some(p) = hi_out.as_mut() {
            *p = (res >> 64) as i64;
        }
    }
}
