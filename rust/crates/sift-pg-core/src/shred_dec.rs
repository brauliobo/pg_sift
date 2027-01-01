use core::ffi::{c_char, c_int, c_long};
use core::ptr;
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
unsafe fn to_shred_dec(d: &SiftShredDec) -> ShredDec<'_> {
    unsafe {
        let exp = i64::from(d.ex);
        ShredDec {
            neg: d.neg,
            int_digits: sift_pg_base::guard::opt_slice(d.ip.cast(), d.nint.max(0) as usize),
            frac_digits: sift_pg_base::guard::opt_slice(d.fp.cast(), d.nfrac.max(0) as usize),
            exp,
        }
    }
}
pub unsafe extern "C" fn sift_shred_dec_parse(s: *const c_char, len: c_int, d: *mut SiftShredDec) -> bool {
    unsafe {
        if d.is_null() {
            return false;
        }
        ptr::write(d, SiftShredDec { neg: false, ip: ptr::null(), nint: 0, fp: ptr::null(), nfrac: 0, ex: 0 });
        if s.is_null() || len <= 0 {
            return false;
        }
        let bytes = sift_pg_base::guard::opt_slice(s.cast::<u8>(), len.max(0) as usize);
        let Some(parsed) = ShredDec::parse(bytes) else {
            return false;
        };
        *d = SiftShredDec {
            neg: parsed.neg,
            ip: parsed.int_digits.as_ptr().cast(),
            nint: parsed.int_digits.len() as i32,
            fp: parsed.frac_digits.as_ptr().cast(),
            nfrac: parsed.frac_digits.len() as i32,
            ex: parsed.exp,
        };

        true
    }
}
pub unsafe fn sift_shred_dec_integral(d: &SiftShredDec) -> Option<u64> {
    unsafe { to_shred_dec(d) }.to_integral_mag()
}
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
        let bytes = sift_pg_base::guard::opt_slice(text.cast::<u8>(), len.max(0) as usize);
        match dec.to_float(bytes, is4) {
            Some(v) => {
                *out = v;
                true
            }
            None => false,
        }
    }
}
