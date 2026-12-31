use crate::table::host_helpers::si_append;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f1_store::ver_xstamp::{cver_decode, cver_encode};
pub unsafe extern "C" fn sift_rs_cver_encode(
    v: *const u32,
    n: u32,
    out: *mut sift_abi::ffi::CStringInfoData,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || si_append(out.cast(), &sift_cver_encode(crate::guard::opt_slice(v, n as usize))))
    }
}
pub fn sift_cver_encode(vals: &[u32]) -> Vec<u8> {
    if vals.is_empty() { Vec::new() } else { cver_encode(vals) }
}
pub unsafe extern "C" fn sift_cver_decode(p: *const u8, len: usize, n: u32, out: *mut u32) -> bool {
    if p.is_null() || out.is_null() || len < 5 || n == 0 {
        return false;
    }
    let (raw, dst) = unsafe { (crate::guard::opt_slice(p, len), crate::guard::opt_slice_mut(out, n as usize)) };
    cver_decode(raw, dst)
}
