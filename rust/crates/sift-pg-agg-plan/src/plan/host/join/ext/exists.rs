use super::*;
use crate::plan::join::pg::u64_p;
pub fn quals_sel(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    Ok(invoke::f64_ptr_ptr_int(
        sift_agg_quals_sel as *mut c_void,
        a,
        b,
        0,
    )?)
}
pub fn reads_other_score(a: *mut c_void, b: u64) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_u32(
        sift_agg_reads_other_score as *mut c_void,
        a,
        b,
    )?)
}
pub fn quals_in_order(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    Ok(u64_p(invoke::ptr_ptr_ptr(
        sift_agg_quals_in_order as *mut c_void,
        a,
        b,
    )?))
}
pub fn guarded_qual(a: *mut c_void, b: *mut c_void, value0: *mut c_void) -> Result<u64, SiftError> {
    Ok(u64_p(invoke::ptr_ptr_ptr_ptr(
        sift_agg_guarded_qual as *mut c_void,
        a,
        b,
        value0,
    )?))
}
pub fn exists_main_unique(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr(
        sift_agg_exists_main_unique as *mut c_void,
        a,
        b,
    )?)
}
pub fn exists_in_stmt(
    a: *mut c_void,
    b: *mut c_void,
    value0: *mut c_void,
) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr_ptr(
        sift_agg_exists_in_stmt as *mut c_void,
        a,
        b,
        value0,
    )?)
}
pub fn exists_join_clause(
    a: *mut c_void,
    b: *mut c_void,
    value0: *mut c_void,
) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr_ptr(
        sift_agg_exists_join_clause as *mut c_void,
        a,
        b,
        value0,
    )?)
}
pub fn exists_test_subplan(
    a: *mut c_void,
    b: *mut c_void,
    value0: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    Ok(invoke::ptr_ptr_ptr_ptr(
        sift_agg_exists_test_subplan as *mut c_void,
        a,
        b,
        value0,
    )?)
}
pub fn exists_join(a: *mut c_void, b: *mut c_void, value0: *mut c_void) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr_ptr(
        sift_agg_exists_join as *mut c_void,
        a,
        b,
        value0,
    )?)
}
pub fn exists_test_dim(
    a: *mut c_void,
    b: *mut c_void,
    value0: *mut c_void,
) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr_ptr(
        sift_agg_exists_test_dim as *mut c_void,
        a,
        b,
        value0,
    )?)
}
pub fn exists_subplan(a: u64) -> Result<*mut c_void, SiftError> {
    Ok(invoke::ptr_ptr(
        sift_agg_exists_subplan as *mut c_void,
        a as usize as *mut c_void,
    )?)
}
pub fn exists_exists_split(
    a: *mut c_void,
    b: *mut c_void,
    value0: *mut c_void,
) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr_ptr(
        sift_agg_exists_split as *mut c_void,
        a,
        b,
        value0,
    )?)
}
pub fn exists_test_dim_of(a: *mut c_void, b: *mut c_void) -> Result<*mut c_void, SiftError> {
    Ok(invoke::ptr_ptr_ptr(
        sift_agg_exists_test_dim_of as *mut c_void,
        a,
        b,
    )?)
}
pub fn exists_split_else(a: *mut c_void) -> Result<*mut c_void, SiftError> {
    Ok(invoke::ptr_ptr(
        sift_agg_exists_split_else as *mut c_void,
        a,
    )?)
}
