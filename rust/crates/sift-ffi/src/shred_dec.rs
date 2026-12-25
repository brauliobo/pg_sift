//! C-ABI FFI exports for JSON decimal parsing (`src/col/shred/dec.c`),
//! backed by `sift_shred::dec::ShredDec`.

use core::ffi::{c_char, c_int, c_long};
use core::ptr;
use core::slice;

use sift_shred::dec::ShredDec;

/// C-ABI mirror of `SiftShredDec` in `src/col/shred/int.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftShredDec {
    pub neg: bool,
    pub ip: *const c_char,
    pub nint: c_int,
    pub fp: *const c_char,
    pub nfrac: c_int,
    pub ex: c_long,
}

#[inline]
unsafe fn c_digits<'a>(p: *const c_char, n: c_int) -> &'a [u8] {
    if n > 0 && !p.is_null() {
        // SAFETY: caller guarantees `p` holds `n` readable bytes.
        unsafe { slice::from_raw_parts(p.cast::<u8>(), n as usize) }
    } else {
        &[]
    }
}

#[inline]
unsafe fn to_shred_dec<'a>(d: &SiftShredDec) -> ShredDec<'a> {
    #[allow(clippy::useless_conversion)]
    let exp = i64::from(d.ex);
    ShredDec {
        neg: d.neg,
        // SAFETY: caller guarantees `d.ip` holds `d.nint` readable bytes.
        int_digits: unsafe { c_digits(d.ip, d.nint) },
        // SAFETY: caller guarantees `d.fp` holds `d.nfrac` readable bytes.
        frac_digits: unsafe { c_digits(d.fp, d.nfrac) },
        exp,
    }
}

/// Parses `[+-]digits[.digits][(e|E)[+-]digits]` covering `s[..len]`.
///
/// # Safety
/// `s` must point to `len` readable bytes when `len > 0`; `d` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_dec_parse(
    s: *const c_char,
    len: c_int,
    d: *mut SiftShredDec,
) -> bool {
    if d.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `d` is writable.
    unsafe {
        ptr::write(
            d,
            SiftShredDec {
                neg: false,
                ip: ptr::null(),
                nint: 0,
                fp: ptr::null(),
                nfrac: 0,
                ex: 0,
            },
        );
    }
    if s.is_null() || len <= 0 {
        return false;
    }
    // SAFETY: caller guarantees `s` holds `len` readable bytes.
    let bytes = unsafe { slice::from_raw_parts(s.cast::<u8>(), len as usize) };
    let Some(parsed) = ShredDec::parse(bytes) else {
        return false;
    };
    let base = bytes.as_ptr() as usize;
    let ip_off = parsed.int_digits.as_ptr() as usize - base;
    let fp_off = parsed.frac_digits.as_ptr() as usize - base;
    // SAFETY: offsets lie within `s[..=len]` and `d` is writable.
    #[allow(trivial_numeric_casts)]
    unsafe {
        *d = SiftShredDec {
            neg: parsed.neg,
            ip: s.add(ip_off),
            nint: parsed.int_digits.len() as c_int,
            fp: s.add(fp_off),
            nfrac: parsed.frac_digits.len() as c_int,
            ex: parsed.exp as c_long,
        };
    }
    true
}

/// Extracts the unsigned integer magnitude when `d` is an integer below `10^19`.
///
/// # Safety
/// `d` must be a parsed `SiftShredDec` whose slices are still live; `mag` must be writable.
pub unsafe extern "C" fn sift_shred_dec_integral(d: *const SiftShredDec, mag: *mut u64) -> bool {
    if d.is_null() || mag.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `d` and live backing slices.
    let dec = unsafe { to_shred_dec(&*d) };
    match dec.to_integral_mag() {
        Some(m) => {
            // SAFETY: caller guarantees `mag` is writable.
            unsafe { *mag = m };
            true
        }
        None => {
            // SAFETY: caller guarantees `mag` is writable.
            unsafe { *mag = 0 };
            false
        }
    }
}

/// Converts a parsed decimal literal to `f32` (promoted) or `f64`.
///
/// # Safety
/// `d` must be valid, `text` must hold `len` readable bytes, and `out` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_dec_float(
    d: *const SiftShredDec,
    text: *const c_char,
    len: c_int,
    is4: bool,
    out: *mut f64,
) -> bool {
    if d.is_null() || text.is_null() || len <= 0 || out.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `d` and `text[..len]`.
    let dec = unsafe { to_shred_dec(&*d) };
    // SAFETY: caller guarantees `text` holds `len` readable bytes.
    let bytes = unsafe { slice::from_raw_parts(text.cast::<u8>(), len as usize) };
    match dec.to_float(bytes, is4) {
        Some(v) => {
            // SAFETY: caller guarantees `out` is writable.
            unsafe { *out = v };
            true
        }
        None => false,
    }
}
