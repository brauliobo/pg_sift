#![cfg(feature = "host-pg")]
use crate::plan::host::pg;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_sys::pg as sys;
pub fn set_distinct_tag(p: PgRef<'_, sys::OpExpr>) {
    crate::plan::fields::write_fields!(p, xpr = sys::Expr { type_: sys::NodeTag::T_DistinctExpr });
}
#[inline]
pub(crate) fn is_const_list(n: Option<PgRef<'_, sys::ArrayExpr>>) -> bool {
    n.is_some_and(|array| {
        !array.multidims() && array.elements().iter().all(|item| item.and_then(|v| v.cast::<sys::Const>()).is_some())
    })
}
pub(crate) use pg::{
    assign_group_ref, ast_and_qual as and_qual, ast_ands_explicit as ands_explicit, ast_ands_implicit as ands_implicit,
    ast_copy as copy, ast_has_vars as has_vars, ast_make_and as make_and, ast_make_or as make_or,
    ast_mutable as mutable, ast_returns_set as returns_set, ast_sublink as sublink, ast_subplans as subplans,
    ast_volatile as volatile, ast_window as window, group_clause, sort_expressions, walk_expr_children,
};
pub fn not_argument(value0: crate::pg::NodeOpt<'_>) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let p = value0.as_ptr();

    out[0] = {
        let yes = pg::ast_is_not(p);
        if yes != 0 {
            out[1] = (pg::ast_not_arg(p)) as usize as u64;
        }
        yes
    };
    Ok(out)
}
pub fn nonnullable<'pg>(value0: u64) -> Result<Option<PgRef<'pg, sift_abi::PgBitmapset>>, SiftError> {
    pg::ast_nonnullable(crate::plan::bridge::ir::pg_ptr(value0)).map(|p| crate::plan::host::invoke::opt_ref!(p))
}
pub fn varnos<'pg>(
    root: Option<PgRef<'_, sys::PlannerInfo>>,
    expr: Option<PgRef<'pg, sys::Node>>,
    level: u64,
) -> Result<sift_pg_base::pg::borrow::PgSet<'pg>, SiftError> {
    let Some(expr) = expr else { return Ok(sift_pg_base::pg::borrow::PgSet::EMPTY) };
    if level == u64::MAX {
        return sift_pg_base::pg::planner::varnos(root, expr);
    }
    let set = pg::ast_varnos_at_level(expr.as_ptr().cast(), root.as_ptr().cast(), level as i64)?;
    Ok(crate::plan::host::invoke::raw!(sift_pg_base::pg::borrow::PgSet::from_raw(set.cast())))
}
pub(crate) use pg::bool_const;
pub fn coerce(value0: u64, value1: u64, value2: u64, value3: u64, value4: u64) -> Result<u64, SiftError> {
    Ok((pg::ast_coerce(crate::plan::bridge::ir::pg_ptr(value0), value1, value2, value3 as i64, value4)?) as usize
        as u64)
}
pub fn make_string(value0: Option<PgRef<'_, core::ffi::c_char>>) -> Result<u64, SiftError> {
    Ok((pg::make_string(value0.as_ptr().cast::<PgNode>(), 0)?) as usize as u64)
}
pub fn make_alias(
    value0: Option<PgRef<'_, core::ffi::c_char>>,
    value1: PgListRef<'_, sift_pg_sys::Node>,
) -> Result<u64, SiftError> {
    Ok((pg::make_alias(value0.as_ptr().cast::<PgNode>(), 0, value1.as_ptr().cast::<PgNode>())?) as usize as u64)
}
pub(crate) use pg::from_expr;
pub fn make_func(value0: u64, value1: u64, value2: PgListRef<'_, sift_pg_sys::Node>) -> Result<u64, SiftError> {
    Ok((pg::make_func(value0, value1, value2.as_ptr().cast::<PgNode>(), 0, 0, 0)?) as usize as u64)
}
pub fn var_from_entry(value0: u64, value1: Option<PgRef<'_, sys::TargetEntry>>) -> Result<u64, SiftError> {
    Ok((pg::var_from_entry(value0, value1.as_ptr().cast::<PgNode>())?) as usize as u64)
}
