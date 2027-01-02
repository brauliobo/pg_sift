use crate::table::host_helpers::si_append;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f1_store::ver_xstamp::{cver_decode, cver_encode};
pub extern "C" fn sift_rs_cver_encode(
    v: Option<&u32>,
    n: u32,
    out: &mut sift_abi::ffi::CStringInfoData,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let v = v.map_or(core::ptr::null(), core::ptr::from_ref);
        sift_pg_base::guard::run_ffi_ref(err, || {
            si_append(core::ptr::from_mut(out).cast(), &sift_cver_encode(crate::guard::opt_slice(v, n as usize)))
        })
    }
}
pub fn sift_cver_encode(vals: &[u32]) -> Vec<u8> {
    if vals.is_empty() { Vec::new() } else { cver_encode(vals) }
}
pub extern "C" fn sift_cver_decode(p: Option<&u8>, len: usize, n: u32, out: Option<&mut u32>) -> bool {
    let (Some(p), Some(out)) = (p, out) else {
        return false;
    };
    if len < 5 || n == 0 {
        return false;
    }
    let (raw, dst) = unsafe {
        (
            crate::guard::opt_slice(core::ptr::from_ref(p), len),
            crate::guard::opt_slice_mut(core::ptr::from_mut(out), n as usize),
        )
    };
    cver_decode(raw, dst)
}
