pub use crate::table::col::ktab::SiftW128C;
use core::ffi::{CStr, c_char, c_int};
use core::slice;
use sift_f1_col::wide_codec::{
    NumImgDigits, SIFT_W128_BAD, SIFT_W128_OK, decimal_to_w128, numimg_digits, numimg_from_text,
    numimg_to_text, numimg_valid, w128_to_decimal,
};
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_decimal_to_w128(
    txt: *const c_char,
    scale: c_int,
    out: *mut SiftW128C,
) -> c_int {
    unsafe {
        if txt.is_null() || out.is_null() {
            return SIFT_W128_BAD;
        }
        let raw = CStr::from_ptr(txt).to_bytes();
        match decimal_to_w128(raw, scale) {
            Ok(val) => {
                *out = SiftW128C::from_i128(val);
                SIFT_W128_OK
            }
            Err(code) => code,
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_w128_to_decimal(
    v: SiftW128C,
    scale: c_int,
    buf: *mut c_char,
) -> c_int {
    if buf.is_null() {
        return 0;
    }
    let dst = unsafe { slice::from_raw_parts_mut(buf.cast::<u8>(), 48) };
    w128_to_decimal(v.to_i128(), scale, dst) as c_int
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_numimg_from_text(
    txt: *const c_char,
    out: *mut u8,
    dscale: *mut i32,
) -> u32 {
    unsafe {
        if txt.is_null() || out.is_null() || dscale.is_null() {
            return 0;
        }
        *dscale = 0;
        let raw = CStr::from_ptr(txt).to_bytes();
        let Some((img, ds)) = numimg_from_text(raw) else {
            return 0;
        };
        *dscale = ds;
        slice::from_raw_parts_mut(out, img.len()).copy_from_slice(&img);
        img.len() as u32
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_numimg_valid(img: *const u8, len: u32) -> bool {
    if img.is_null() || len == 0 {
        return false;
    }
    numimg_valid(unsafe { slice::from_raw_parts(img, len as usize) })
}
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
    let (raw, dst) = unsafe {
        (
            crate::guard::opt_slice(img, len as usize),
            crate::guard::opt_slice_mut(buf.cast::<u8>(), cap as usize),
        )
    };
    numimg_to_text(raw, dscale, dst)
}
pub unsafe extern "C" fn sift_col_numimg_digits(
    img: *const u8,
    len: u32,
    neg: *mut bool,
    exp10: *mut i32,
    dig: *mut u8,
    cap: u32,
    nd: *mut u32,
) -> c_int {
    unsafe {
        if img.is_null() || len == 0 {
            return 0;
        }
        let raw = slice::from_raw_parts(img, len as usize);
        if raw[0] == sift_f1_col::wide_codec::SIFT_NIMG_ZERO {
            return i32::from(len == 1);
        }
        if dig.is_null() || neg.is_null() || nd.is_null() {
            return 0;
        }
        let out = crate::guard::opt_slice_mut(dig, cap as usize);
        match numimg_digits(raw, out) {
            NumImgDigits::InvalidOrSpecial => 0,
            NumImgDigits::Zero => 1,
            NumImgDigits::Finite {
                neg: n_val,
                exp10: e_val,
                nd: nd_val,
            } => {
                sift_pg_base::guard::write_opt(exp10, e_val);
                *neg = n_val;
                *nd = nd_val;
                2
            }
        }
    }
}
