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
    let ok = sift_agg_series_rte(
        crate::plan::host::invoke::opt_ref!(root.as_ptr()),
        crate::plan::host::invoke::opt_ref!(fact.as_ptr()),
        crate::plan::host::invoke::opt_ref!(elem.as_ptr()),
        crate::plan::host::invoke::opt_ref!(&raw mut out),
    )?;
    Ok(ok.then(|| crate::plan::host::invoke::opt_ref!(out)).flatten())
}
pub fn compile_on(
    ap: &mut crate::plan::abi::rewrite::CAggPlan,
    b: Option<PgRef<'_, sift_pg_sys::pg::Node>>,
    value0: sift_pg_base::pg::borrow::PgListRef<'_, sift_pg_sys::pg::Node>,
) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::rewrites::plan::compile_on_impl(ap, b, value0)?))
}
