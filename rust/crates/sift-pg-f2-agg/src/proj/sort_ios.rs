use crate::proj::sort::sift_r3_pg_sort_bound_fixed;
use sift_host::SiftError;

pub const SORT_IOS_MAX: usize = 8;

pub(crate) fn sift_r3_rs_sort_bound_fixed(e: Option<&sift_abi::PgNode>) -> Result<bool, SiftError> {
    let Some(e) = e else {
        return Ok(true);
    };
    sift_r3_pg_sort_bound_fixed(e)
}
