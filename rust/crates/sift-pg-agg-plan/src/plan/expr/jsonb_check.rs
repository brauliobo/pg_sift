//! Direct C-ABI export of `sift_agg_jsonb_srf_want_type` backed by
//! `#![forbid(unsafe_code)]` `sift_agg_vexpr::jsonb_check_ops`.

use core::ffi::c_char;
use core::ptr;

use sift_agg_vexpr::jsonb_check_ops::jsonb_srf_want_type;

/// Direct C-ABI export of `sift_agg_jsonb_srf_want_type`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_jsonb_srf_want_type(funcid: u32) -> *const c_char {
    match jsonb_srf_want_type(funcid) {
        Some("array") => c"array".as_ptr(),
        Some("object") => c"object".as_ptr(),
        _ => ptr::null(),
    }
}
