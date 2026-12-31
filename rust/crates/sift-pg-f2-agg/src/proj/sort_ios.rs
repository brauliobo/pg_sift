use crate::proj::sort::{sift_r3_pg_sort_bound_fixed, sift_r3_pg_sort_plan_limit_vals};
use core::ffi::{c_int, c_void};
use sift_f2_agg::proj::limit_rows;
use sift_host::SiftError;

pub const SORT_IOS_MAX: usize = 8;

pub(crate) unsafe fn sift_r3_rs_sort_bound_fixed(e: *const c_void) -> Result<bool, SiftError> {
    if e.is_null() {
        return Ok(true);
    }
    unsafe { sift_r3_pg_sort_bound_fixed(e) }
}

pub(crate) unsafe fn sift_r3_rs_sort_plan_limit(
    root: *mut sift_abi::HostPlannerInfo,
    q: *const c_void,
    guess: i64,
) -> Result<c_int, SiftError> {
    let (n, off) = unsafe { sift_r3_pg_sort_plan_limit_vals(root, q, guess)? };
    Ok(limit_rows(n, off))
}
