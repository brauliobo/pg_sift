use super::*;
pub fn unnest_pairs_cost(a: *mut sift_abi::PgNode, b: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    // SAFETY: `a` is a live `CAggPlan` and `b` is a live `RelOptInfo`.
    Ok(unsafe { crate::plan::unnest::plan_cost::unnest_pairs_cost_inner(&mut *a.cast(), b.cast()) }?.to_bits())
}
pub fn unnest_ready(a: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    // SAFETY: `a` is a live `CAggPlan`.
    Ok(u64::from(unsafe { crate::plan::unnest::plan::unnest_ready_inner(&mut *a.cast()) }?))
}
pub fn series_quals(a: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(unsafe { sift_agg_series_quals((a).cast()) }.map(u64::from)?)
}
pub fn series_cost(a: u64) -> Result<u64, SiftError> {
    Ok(sift_agg_series_cost(f64::from_bits(a)).to_bits())
}
pub fn series_rte(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(unsafe { sift_agg_series_rte((a).cast(), (b).cast(), (value0).cast(), (value1).cast()) }.map(u64::from)?)
}
pub fn series_seed(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
    value1: u64,
) -> Result<u64, SiftError> {
    Ok(unsafe { sift_agg_series_seed((a).cast(), (b).cast(), (value0).cast(), value1 != 0) }.map(u64::from)?)
}
pub fn unnest_seed_test_dims(a: *mut sift_abi::PgNode, b: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(unsafe { crate::plan::unnest::test_dim_plan::unnest_seed_test_dims_impl(&mut *a.cast(), b.cast())? }))
}
pub fn unnest_column(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    match unsafe { crate::plan::unnest::jsonb_seed::unnest_column_inner(&mut *a.cast(), b)? } {
        Some(col) => {
            unsafe { *value0.cast::<sift_pg_agg_abi::core_expr_str::CSiftAggCol>() = col };
            Ok(1)
        }
        None => Ok(0),
    }
}
pub fn unnest_split_flag(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(
        unsafe { crate::plan::unnest::exists::plan::unnest_split_flag_impl(&*a.cast(), b.cast(), value0.cast())? }
            as i64 as u64,
    )
}
pub fn unnest_tests_exact_safe(a: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(unsafe { sift_agg_unnest_tests_exact_safe((a).cast_const().cast()) }.map(u64::from)?)
}
pub fn unnest_test_elem_col(
    a: *mut sift_abi::PgNode,
    b: u64,
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    match unsafe {
        crate::plan::unnest::test_dim_plan::unnest_test_elem_col_impl(&mut *a.cast(), b as i32, value0.cast())?
    } {
        Some(col) => {
            unsafe { *value1.cast::<sift_pg_agg_abi::core_expr_str::CSiftAggCol>() = col };
            Ok(1)
        }
        None => Ok(0),
    }
}
pub fn unnest_test_info(
    a: *mut sift_abi::PgNode,
    b: u64,
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
    value2: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    unsafe {
        let Some(info) = crate::plan::unnest::exists::plan::unnest_test_info_inner(&*a.cast(), b as i32, true)? else {
            return Ok(0);
        };
        crate::guard::write_opt(value0.cast(), info.elem_rel);
        crate::guard::write_opt(value1.cast(), info.elem_map);
        crate::guard::write_opt(value2.cast(), info.stream);
        Ok(1)
    }
}
pub fn test_dim_keys_exact_safe(a: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(unsafe { sift_agg_test_dim_keys_exact_safe((a).cast_const().cast()) }.map(u64::from)?)
}
pub fn pg_derived_col(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: &mut sift_pg_agg_abi::core_expr_str::CSiftAggCol,
) -> Result<u64, SiftError> {
    Ok(u64::from(cols_api::pg_derived_col_rs(a, b, false, value0)?))
}
pub fn read_of(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: &mut sift_pg_agg_abi::core_expr_str::CSiftAggCol,
) -> Result<u64, SiftError> {
    Ok(u64::from(cols_api::read_of_rs(a, b, false, value0)?))
}
pub fn plan_read_column(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: u64,
    value1: &mut sift_pg_agg_abi::core_expr_str::CSiftAggCol,
) -> Result<u64, SiftError> {
    Ok(u64::from(cols_api::plan_read_column_rs(a, b, value0 != 0, value1)?))
}
pub fn plan_doc_column(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: &mut sift_pg_agg_abi::core_expr_str::CSiftAggCol,
) -> Result<u64, SiftError> {
    Ok(u64::from(cols_api::plan_doc_column_rs(a, crate::plan::join::pg::u64_p(b), value0)?))
}
pub fn plan_unnest_keys(a: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::cte::cols::plan_unnest_keys_rs(a)?))
}
pub fn plan_json_vars(a: *mut sift_abi::PgNode, b: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(crate::pg::node_ptr(crate::plan::cte::cols_api::plan_json_vars_or_test_rs(
        a,
        crate::plan::join::pg::u64_p(b),
        false,
        false,
    )?))
}
pub fn each_value_read(a: *mut sift_abi::PgNode, b: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(unsafe { crate::plan::unnest::jsonb_seed::each_value_read_impl(&mut *a.cast(), b.cast())? }))
}
pub fn star_column(
    p: *mut sift_abi::PgNode,
    e: *mut sift_abi::PgNode,
) -> Result<Option<sift_pg_agg_abi::core_expr_str::CSiftAggCol>, SiftError> {
    // SAFETY: `p` is the live plan being seeded.
    crate::plan::star::columns::column(unsafe { &mut *p.cast() }, e)
}
pub fn rows_compile(a: &mut crate::plan::abi::rewrite::CAggPlan, b: u64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::tail::topn_rows::rows_compile_impl(a, b as u32)?))
}
pub fn compile_on(
    ap: &mut crate::plan::abi::rewrite::CAggPlan,
    b: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>>,
    value0: sift_pg_base::pg::borrow::PgListRef<'_, sift_pg_sys::pg::Node>,
) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::rewrites::plan::compile_on_impl(ap, b, value0)?))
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
    // SAFETY: `a` is null or a live PG node.
    sift_cte_series_nonempty(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(a) }, None).map(u64::from)
}
pub fn cte_func_series_nonempty(a: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    func_series_nonempty(sift_plan_ir::pg_ast::PgPtr::new(a)).map(u64::from)
}
