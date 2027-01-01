pub use crate::f2::storage::abi::CTierReadReq;
use core::ffi::{CStr, c_char};
use sift_f2_tier::policy::validate_tier_cache_dir;
pub unsafe extern "C" fn sift_rs_tier_validate_cache_dir_raw(
    dir: *const c_char,
    data_dir: *const c_char,
) -> *const c_char {
    unsafe {
        let d = if dir.is_null() { "" } else { CStr::from_ptr(dir).to_str().unwrap_or("") };
        let dd = if data_dir.is_null() { None } else { CStr::from_ptr(data_dir).to_str().ok() };
        match validate_tier_cache_dir(d, dd) {
            Ok(()) => core::ptr::null(),
            Err(e) if e.msg.contains("..") => c"sift.tier_cache_dir must not contain \"..\" path components.".as_ptr(),
            Err(e) if e.msg.contains("outside") => {
                c"sift.tier_cache_dir must be outside the PostgreSQL data directory so base backups do not include it."
                    .as_ptr()
            }
            Err(_) => c"sift.tier_cache_dir must be empty or an absolute path shorter than 400 bytes.".as_ptr(),
        }
    }
}
