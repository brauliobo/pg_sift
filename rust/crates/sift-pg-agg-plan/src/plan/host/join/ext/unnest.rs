use super::*;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_sys::pg::{FuncExpr, Node};

pub fn series_cost(a: u64) -> Result<u64, SiftError> {
    Ok(sift_agg_series_cost(f64::from_bits(a)).to_bits())
}
pub fn series_rte<'a>(
    root: PgRef<'a, Node>,
    fact: PgRef<'a, Node>,
    elem: PgRef<'a, Node>,
) -> Result<Option<PgRef<'a, FuncExpr>>, SiftError> {
    let mut out: *mut FuncExpr = ptr::null_mut();
    unsafe {
        let ok = sift_agg_series_rte(
            root.as_ptr().cast(),
            fact.as_ptr().cast(),
            elem.as_ptr().cast(),
            (&raw mut out).cast(),
        )?;
        Ok(ok.then(|| PgRef::from_raw(out)).flatten())
    }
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
