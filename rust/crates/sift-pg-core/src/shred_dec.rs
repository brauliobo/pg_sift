use core::ffi::{c_char, c_int, c_long};
use core::{ptr, slice};
use sift_shred::dec::ShredDec;
/// C-ABI mirror of `SiftShredDec` in `src/col/shred/ffi.h`.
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
        unsafe { slice::from_raw_parts(p.cast::<u8>(), n as usize) }
    } else {
        &[]
    }
}
#[inline]
fn to_shred_dec<'a>(d: &SiftShredDec) -> ShredDec<'a> {
    unsafe {
        #[allow(clippy::useless_conversion)]
        let exp = i64::from(d.ex);
        ShredDec {
            neg: d.neg,
            int_digits: c_digits(d.ip, d.nint),
            frac_digits: c_digits(d.fp, d.nfrac),
            exp,
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_dec_parse(
    s: *const c_char,
    len: c_int,
    d: *mut SiftShredDec,
) -> bool {
    unsafe {
        if d.is_null() {
            return false;
        }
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
        if s.is_null() || len <= 0 {
            return false;
        }
        let bytes = slice::from_raw_parts(s.cast::<u8>(), len as usize);
        let Some(parsed) = ShredDec::parse(bytes) else {
            return false;
        };
        let base = bytes.as_ptr() as usize;
        let ip_off = parsed.int_digits.as_ptr() as usize - base;
        let fp_off = parsed.frac_digits.as_ptr() as usize - base;
        #[allow(trivial_numeric_casts)]
        {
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
}
pub unsafe extern "C" fn sift_shred_dec_integral(d: *const SiftShredDec, mag: *mut u64) -> bool {
    unsafe {
        if d.is_null() || mag.is_null() {
            return false;
        }
        let dec = to_shred_dec(&*d);
        match dec.to_integral_mag() {
            Some(m) => {
                *mag = m;
                true
            }
            None => {
                *mag = 0;
                false
            }
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_dec_float(
    d: *const SiftShredDec,
    text: *const c_char,
    len: c_int,
    is4: bool,
    out: *mut f64,
) -> bool {
    unsafe {
        if d.is_null() || text.is_null() || len <= 0 || out.is_null() {
            return false;
        }
        let dec = to_shred_dec(&*d);
        let bytes = slice::from_raw_parts(text.cast::<u8>(), len as usize);
        match dec.to_float(bytes, is4) {
            Some(v) => {
                *out = v;
                true
            }
            None => false,
        }
    }
}
