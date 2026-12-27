use crate::table::host_helpers::si_append;
use core::ffi::c_void;
use core::slice;
use sift_f1_store::ver_xstamp::{cver_decode, cver_encode};
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cver_encode(v: *const u32, n: u32, out: *mut c_void) {
    unsafe {
        if v.is_null() || out.is_null() || n == 0 {
            return;
        }
        let vals = slice::from_raw_parts(v, n as usize);
        let buf = cver_encode(vals);
        let _ = si_append(out, &buf);
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cver_decode(p: *const u8, len: usize, n: u32, out: *mut u32) -> bool {
    if p.is_null() || out.is_null() || len < 5 || n == 0 {
        return false;
    }
    let (raw, dst) = unsafe {
        (
            slice::from_raw_parts(p, len),
            slice::from_raw_parts_mut(out, n as usize),
        )
    };
    cver_decode(raw, dst)
}
