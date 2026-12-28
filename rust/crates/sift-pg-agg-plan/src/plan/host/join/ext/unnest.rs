use super::*;
pub fn series_quals(a: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr(
        sift_agg_series_quals as *mut sift_abi::PgNode,
        a,
    )?)
}
pub fn series_cost(a: u64) -> Result<u64, SiftError> {
    Ok(invoke::f64_f64(
        sift_agg_series_cost as *mut sift_abi::PgNode,
        a,
    )?)
}
pub fn unnest_pairs_cost(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    // SAFETY: `a` is a live `CAggPlan` and `b` is a live `RelOptInfo`.
    Ok(unsafe { crate::plan::unnest::plan_cost::unnest_pairs_cost_inner(a, b.cast()) }?.to_bits())
}
pub fn unnest_rte_joined(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr_ptr_ptr(
        sift_agg_unnest_rte_joined as *mut sift_abi::PgNode,
        a,
        b,
        value0,
        value1,
    )?)
}
pub fn series_rte(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr_ptr_ptr(
        sift_agg_series_rte as *mut sift_abi::PgNode,
        a,
        b,
        value0,
        value1,
    )?)
}
pub fn series_seed(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
    value1: u64,
) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr_ptr_bool(
        sift_agg_series_seed as *mut sift_abi::PgNode,
        a,
        b,
        value0,
        value1,
    )?)
}
pub fn unnest_seed(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
    value1: u64,
) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr_ptr_bool(
        sift_agg_unnest_seed as *mut sift_abi::PgNode,
        a,
        b,
        value0,
        value1,
    )?)
}
pub fn unnest_tests_seed(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr_ptr(
        sift_agg_unnest_tests_seed as *mut sift_abi::PgNode,
        a,
        b,
        value0,
    )?)
}
pub fn unnest_seed_test_dims(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr(
        sift_agg_unnest_seed_test_dims as *mut sift_abi::PgNode,
        a,
        b,
    )?)
}
pub fn unnest_ready(a: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    // SAFETY: `a` is a live `CAggPlan`.
    Ok(u64::from(unsafe {
        crate::plan::unnest::plan::unnest_ready_inner(a)
    }?))
}
pub fn unnest_column(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr_ptr(
        sift_agg_unnest_column as *mut sift_abi::PgNode,
        a,
        b,
        value0,
    )?)
}
pub fn unnest_split_flag(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(invoke::int_ptr_ptr_ptr(
        sift_agg_unnest_split_flag as *mut sift_abi::PgNode,
        a,
        b,
        value0,
    )?)
}
pub fn unnest_test_ri(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr(
        sift_agg_unnest_test_ri as *mut sift_abi::PgNode,
        a,
        b,
    )?)
}
pub fn unnest_tests_exact_safe(a: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr(
        sift_agg_unnest_tests_exact_safe as *mut sift_abi::PgNode,
        a,
    )?)
}
pub fn unnest_where_order_unsafe(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr(
        sift_agg_unnest_where_order_unsafe as *mut sift_abi::PgNode,
        a,
        b,
    )?)
}
pub fn unnest_test_elem_col(
    a: *mut sift_abi::PgNode,
    b: u64,
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_int_ptr_ptr(
        sift_agg_unnest_test_elem_col as *mut sift_abi::PgNode,
        a,
        b,
        value0,
        value1,
    )?)
}
pub fn unnest_test_info(
    a: *mut sift_abi::PgNode,
    b: u64,
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
    value2: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_int_bool_ptr_ptr_ptr_ptr_ptr(
        sift_agg_unnest_test_info as *mut sift_abi::PgNode,
        a,
        b,
        1,
        value0,
        value1,
        value2,
        ptr::null_mut(),
        ptr::null_mut(),
    )?)
}
pub fn test_dim_keys_exact_safe(a: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr(
        sift_agg_test_dim_keys_exact_safe as *mut sift_abi::PgNode,
        a,
    )?)
}
pub fn pg_derived_col(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(u64::from(cols_api::pg_derived_col_rs(a, b, false, value0)?))
}
pub fn read_of(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(u64::from(cols_api::read_of_rs(a, b, false, value0)?))
}
pub fn plan_read_column(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: u64,
    value1: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(u64::from(cols_api::plan_read_column_rs(
        a,
        b,
        value0 != 0,
        value1,
    )?))
}
pub fn plan_doc_column(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(u64::from(cols_api::plan_doc_column_rs(
        a,
        crate::plan::join::pg::u64_p(b),
        value0,
    )?))
}
pub fn plan_unnest_keys(a: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::cte::cols::plan_unnest_keys_rs(a)?))
}
pub fn plan_json_vars(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(invoke::ptr_ptr_ptr_bool(
        sift_agg_plan_json_vars as *mut sift_abi::PgNode,
        a,
        b,
        0,
    )?)
}
pub fn each_value_read(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr(
        sift_agg_each_value_read as *mut sift_abi::PgNode,
        a,
        b,
    )?)
}
pub fn star_column(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr_ptr(
        sift_agg_star_column as *mut sift_abi::PgNode,
        a,
        b,
        value0,
    )?)
}
pub fn rows_compile(a: *mut sift_abi::PgNode, b: u64) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_u32(
        sift_agg_rows_compile as *mut sift_abi::PgNode,
        a,
        b,
    )?)
}
pub fn compile_on(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::rewrites::plan::compile_on_impl(
        a.cast(),
        b,
        value0,
    )?))
}
pub fn compile_fact(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
    value2: *mut sift_abi::PgNode,
    value3: *mut sift_abi::PgNode,
    value4: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr_ptr_ptr_ptr_ptr_ptr(
        sift_agg_compile_fact as *mut sift_abi::PgNode,
        a,
        b,
        value0,
        value1,
        value2,
        value3,
        value4,
    )?)
}
pub fn cte_series_nonempty(a: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr(
        sift_cte_series_nonempty as *mut sift_abi::PgNode,
        a,
        ptr::null_mut(),
    )?)
}
pub fn cte_func_series_nonempty(a: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr(
        sift_cte_func_series_nonempty as *mut sift_abi::PgNode,
        a,
    )?)
}
