//! Thin C-ABI FFI shims for wide leaf values (`src/core/wide_datum.h`),
//! delegating all decimal/w128/numeric-image codecs to `#![forbid(unsafe_code)]`
//! `sift_f1_col::wide_codec`.

use core::ffi::{CStr, c_char, c_int};
use core::slice;

use sift_f1_col::wide_codec::{
    NumImgDigits, SIFT_W128_BAD, SIFT_W128_OK, decimal_to_w128, numimg_digits, numimg_from_text,
    numimg_to_text, numimg_valid, w128_to_decimal,
};

/// C-ABI mirror of `typedef __int128 sift_w128 __attribute__((aligned(8)))`.
///
/// Two 64-bit integer eightbytes match SysV x86_64/AArch64 register passing and
/// 8-byte alignment in structs/pointers without triggering `improper_ctypes`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftW128C {
    pub lo: u64,
    pub hi: i64,
}

impl SiftW128C {
    #[inline]
    pub(crate) fn from_i128(v: i128) -> Self {
        Self {
            lo: v as u64,
            hi: (v >> 64) as i64,
        }
    }

    #[inline]
    pub(crate) fn to_i128(self) -> i128 {
        ((self.hi as i128) << 64) | i128::from(self.lo)
    }
}

/// Parses decimal text `txt` scaled by `10^scale` into `*out` (`sift_col_decimal_to_w128`).
///
/// # Safety
/// `txt` must be a valid NUL-terminated C string; `out` must be writable when status is OK.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_decimal_to_w128(
    txt: *const c_char,
    scale: c_int,
    out: *mut SiftW128C,
) -> c_int {
    if txt.is_null() || out.is_null() {
        return SIFT_W128_BAD;
    }
    // SAFETY: caller guarantees `txt` is NUL-terminated.
    let raw = unsafe { CStr::from_ptr(txt) }.to_bytes();
    match decimal_to_w128(raw, scale) {
        Ok(val) => {
            // SAFETY: caller guarantees `out` is writable.
            unsafe { *out = SiftW128C::from_i128(val) };
            SIFT_W128_OK
        }
        Err(code) => code,
    }
}

/// Formats `v / 10^scale` as NUL-terminated decimal text into `buf` (`sift_col_w128_to_decimal`).
///
/// # Safety
/// `buf` must have at least `SIFT_COL_W128_TEXT` (48) writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_w128_to_decimal(
    v: SiftW128C,
    scale: c_int,
    buf: *mut c_char,
) -> c_int {
    if buf.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `buf` has room for at least 48 bytes.
    let dst = unsafe { slice::from_raw_parts_mut(buf.cast::<u8>(), 48) };
    w128_to_decimal(v.to_i128(), scale, dst) as c_int
}

/// Encodes PostgreSQL `numeric_out` text as canonical byte-orderable numeric image.
///
/// # Safety
/// `txt` must be NUL-terminated; `out` must hold `SIFT_NIMG_MAXLEN(strlen(txt))` writable bytes;
/// `dscale` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_numimg_from_text(
    txt: *const c_char,
    out: *mut u8,
    dscale: *mut i32,
) -> u32 {
    if txt.is_null() || out.is_null() || dscale.is_null() {
        return 0;
    }
    // SAFETY: `dscale` is valid and writable.
    unsafe { *dscale = 0 };
    // SAFETY: caller guarantees `txt` is NUL-terminated.
    let raw = unsafe { CStr::from_ptr(txt) }.to_bytes();
    let Some((img, ds)) = numimg_from_text(raw) else {
        return 0;
    };
    // SAFETY: `dscale` is writable and `out` holds at least `img.len()` bytes.
    unsafe {
        *dscale = ds;
        slice::from_raw_parts_mut(out, img.len()).copy_from_slice(&img);
    }
    img.len() as u32
}

/// Validates whether `img[0..len]` is a canonical numeric image.
///
/// # Safety
/// `img` must be readable for `len` bytes when `len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_numimg_valid(img: *const u8, len: u32) -> bool {
    if img.is_null() || len == 0 {
        return false;
    }
    // SAFETY: caller guarantees `img` has `len` readable bytes.
    numimg_valid(unsafe { slice::from_raw_parts(img, len as usize) })
}

/// Formats canonical numeric image `img[0..len]` with `dscale` fraction digits into `buf[0..cap]`.
///
/// # Safety
/// `img` must be readable for `len` bytes; `buf` must be writable for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_numimg_to_text(
    img: *const u8,
    len: u32,
    dscale: i32,
    buf: *mut c_char,
    cap: u32,
) -> u32 {
    if img.is_null() || buf.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `img[..len]` readable and `buf[..cap]` writable.
    let (raw, dst) = unsafe {
        (
            crate::guard::opt_slice(img, len as usize),
            crate::guard::opt_slice_mut(buf.cast::<u8>(), cap as usize),
        )
    };
    numimg_to_text(raw, dscale, dst)
}

/// Extracts decimal digits of a finite numeric image (`0` = special/invalid, `1` = zero, `2` = finite).
///
/// # Safety
/// `img` must be readable for `len` bytes; `neg`, `exp10`, `nd` must be valid writable pointers;
/// `dig` must be writable for `cap` bytes.
pub unsafe extern "C" fn sift_col_numimg_digits(
    img: *const u8,
    len: u32,
    neg: *mut bool,
    exp10: *mut i32,
    dig: *mut u8,
    cap: u32,
    nd: *mut u32,
) -> c_int {
    if img.is_null() || len == 0 {
        return 0;
    }
    // SAFETY: caller guarantees `img` has `len` readable bytes.
    let raw = unsafe { slice::from_raw_parts(img, len as usize) };
    if raw[0] == sift_f1_col::wide_codec::SIFT_NIMG_ZERO {
        return i32::from(len == 1);
    }
    if dig.is_null() || neg.is_null() || nd.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `dig` has `cap` writable bytes.
    let out = unsafe { crate::guard::opt_slice_mut(dig, cap as usize) };
    match numimg_digits(raw, out) {
        NumImgDigits::InvalidOrSpecial => 0,
        NumImgDigits::Zero => 1,
        NumImgDigits::Finite {
            neg: n_val,
            exp10: e_val,
            nd: nd_val,
        } => {
            // SAFETY: `neg`, `nd`, and optional `exp10` are valid writable pointers.
            unsafe {
                if !exp10.is_null() {
                    *exp10 = e_val;
                }
                *neg = n_val;
                *nd = nd_val;
            }
            2
        }
    }
}
