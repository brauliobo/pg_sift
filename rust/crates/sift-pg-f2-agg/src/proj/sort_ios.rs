use crate::proj::sort::sift_r3_pg_sort_bound_fixed;
use core::ffi::c_void;
use sift_host::SiftError;

pub const SORT_IOS_MAX: usize = 8;

pub(crate) unsafe fn sift_r3_rs_sort_bound_fixed(e: *const c_void) -> Result<bool, SiftError> {
    if e.is_null() {
        return Ok(true);
    }
    unsafe { sift_r3_pg_sort_bound_fixed(e) }
}
