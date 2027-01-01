use sift_pg_base::pg::planner;
use sift_pg_sys::pg as sys;
#[cfg(feature = "host-pg")]
pub mod tail;
pub use super::cat_walk::Rewrite;
use super::cat_walk::match_lax_jsonpath_filter;
use super::{cat_ops, u2p};
use crate::pg::NodeOpt;
use crate::plan::host::client::{fd_set, fd_set_ptr, field_pointer};
use crate::plan::host::fields::*;
use crate::plan::host::inlines::new_node;
use crate::plan::host::pg;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::scope::summary;
use core::ptr;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};

use sift_host::SiftError;
pub fn make_var<'p>(
    rti: u64,
    typ: u64,
    typmod: u64,
    collation: u64,
    att: u64,
) -> Result<PgRef<'p, sys::Node>, SiftError> {
    let var = pg::make_var(rti, att as i64, typ, i64::from(typmod as i32), collation, 0)?;
    // SAFETY: makeVar returns a new planner node.
    unsafe { planner::live(var) }
}
pub fn nulltest_arg_fields(arg: PgRef<'_, sys::Node>) -> Result<*mut PgNode, SiftError> {
    new_node(9, [(FD_NULLTEST_ARG, arg.as_ptr() as usize as u64), (FD_NULLTEST_NULLTESTTYPE, 1)])
}
pub fn set_path_startup_cost_fields(a: *mut PgNode, value0: u64, value1: u64, value2: u64) -> Result<(), SiftError> {
    fd_set(a, FD_PATH_STARTUP_COST, value0);
    fd_set(a, FD_PATH_TOTAL_COST, value1);
    fd_set(a, FD_PATH_PARALLEL_SAFE, u64::from(value2 != 0));
    Ok(())
}
pub fn set_path_pathkeys_fields(a: NodeOpt<'_>, value0: u64, value1: u64, value2: u64) -> Result<(), SiftError> {
    fd_set(a.as_ptr(), FD_PATH_PATHKEYS, value0);
    fd_set(a.as_ptr(), FD_CUSTOMPATH_CUSTOM_PATHS, value1);
    fd_set(a.as_ptr(), FD_CUSTOMPATH_CUSTOM_PRIVATE, value2);
    Ok(())
}
pub fn set_plan_targetlist_fields(
    a: u64,
    value0: NodeOpt<'_>,
    value1: NodeOpt<'_>,
    value2: u64,
    value3: u64,
    value4: u64,
    value5: u64,
    value6: u64,
    value7: NodeOpt<'_>,
    value8: u64,
) -> Result<*mut PgNode, SiftError> {
    let cs = new_node(
        22,
        [
            (FD_PLAN_TARGETLIST, (value0.as_ptr()) as usize as u64),
            (FD_SCAN_SCANRELID, 0),
            (FD_CUSTOMSCAN_FLAGS, a & 0xFFFF_FFFF),
            (FD_PLAN_PARALLEL_SAFE, u64::from(value8 != 0)),
        ],
    )?;
    fd_set_ptr(cs, FD_CUSTOMSCAN_CUSTOM_PLANS, value1.as_ptr());
    fd_set(cs, FD_CUSTOMSCAN_CUSTOM_PRIVATE, value2);
    fd_set(cs, FD_CUSTOMSCAN_CUSTOM_SCAN_TLIST, value3);
    fd_set(cs, FD_PLAN_QUAL, value4);
    fd_set(cs, FD_CUSTOMSCAN_CUSTOM_EXPRS, value5);
    fd_set(cs, FD_PLAN_LEFTTREE, value6);
    fd_set_ptr(cs, FD_CUSTOMSCAN_METHODS, value7.as_ptr());
    Ok(cs)
}
pub fn append_oid(a: *mut PgNode, value0: u64) -> Result<(), SiftError> {
    let glob = field_pointer(a, FD_PLANNERINFO_GLOB);
    let cur = field_pointer(glob, FD_PLANNERGLOBAL_RELATIONOIDS);
    let nw = pg::append_oid(cur, value0)?;
    fd_set_ptr(glob, FD_PLANNERGLOBAL_RELATIONOIDS, nw);
    Ok(())
}
pub fn rel_misc_try_index_open(a: u64) -> Result<*mut PgNode, SiftError> {
    let out = cat_ops::rel_misc_try_index_open(a, sift_pg_base::pg::LockMode::ACCESS_SHARE.as_raw() as u64)?;
    Ok(crate::pg::node_ptr(out[0]))
}
pub fn sort_expression(a: u64, b: u64) -> Result<*mut PgNode, SiftError> {
    pg::sort_expression(u2p(a), u2p(b))
}
pub fn walk_expr_children(a: u64) -> Result<u64, SiftError> {
    Ok((pg::walk_expr_children(u2p(a))?) as usize as u64)
}
pub fn table_open(a: u64) -> Result<*mut PgNode, SiftError> {
    pg::table_open(a, sift_pg_base::pg::LockMode::ACCESS_SHARE)
}
pub fn make_integer(a: u64) -> Result<u64, SiftError> {
    Ok((pg::make_integer(a as i64)?) as usize as u64)
}
pub(crate) use checks::single_rel_query;
pub(crate) use pg::{boolean_node, copy_path, copy_target, join_rel, target_from_list, unique_path};
pub fn make_const(
    a: u64,
    value0: u64,
    value1: u64,
    value2: u64,
    value4: u64,
    value5: u64,
) -> Result<*mut PgNode, SiftError> {
    Ok(pg::make_const(a, i64::from(value5 as i32), value0, value1 as i64, value2, 0, u64::from(value4 != 0))?)
}
pub fn index_open(a: u64) -> Result<*mut PgNode, SiftError> {
    pg::index_open(a, sift_pg_base::pg::LockMode::ACCESS_SHARE)
}
pub fn null_const(a: u64, value0: u64, value1: u64) -> Result<u64, SiftError> {
    Ok((pg::null_const(a, i64::from(value0 as i32), value1)?) as usize as u64)
}
pub fn relation_open(a: u64) -> Result<*mut PgNode, SiftError> {
    pg::relation_open(a, sift_pg_base::pg::LockMode::ACCESS_SHARE, u64::from(3 == 4))
}
pub fn cat_ap_relation_open(a: u64) -> Result<*mut PgNode, SiftError> {
    pg::relation_open(a, sift_pg_base::pg::LockMode::ACCESS_SHARE, u64::from(4 == 4))
}
pub fn table_close(a: *mut PgNode, lock: sift_pg_base::pg::LockMode) -> Result<(), SiftError> {
    pg::table_close(a, lock)?;
    Ok(())
}
pub fn change_vars(a: u64, b: u64, value0: u64) -> Result<(), SiftError> {
    pg::ast_change_vars(u2p(a), b, value0, 0)?;
    Ok(())
}
pub fn make_string(a: *mut PgNode) -> Result<u64, SiftError> {
    Ok((pg::make_string(a, 1)?) as usize as u64)
}
pub fn project_path<'p>(
    root: PgRef<'p, sys::PlannerInfo>,
    rel: PgRef<'p, sys::RelOptInfo>,
    target: PgRef<'_, sys::PathTarget>,
) -> Result<PgRef<'p, sys::Path>, SiftError> {
    planner::cost_target(root, target)?;
    let path = rel.cheapest_total_path().ok_or_else(|| SiftError::invariant("scope projection has no input path"))?;
    let projection =
        pg::project_path(root.as_ptr().cast(), rel.as_ptr().cast(), path.as_ptr().cast(), target.as_ptr().cast())?;
    // SAFETY: create_projection_path allocates the path in the planner context.
    unsafe { planner::live(projection) }
}
pub fn deparse(a: *mut PgNode, value0: u64, value1: u64) -> Result<*mut PgNode, SiftError> {
    pg::deparse(a, value0, u64::from(value1 != 0), 0)
}
pub fn deparse_planning(a: *mut PgNode, b: *mut PgNode, value0: u64) -> Result<*mut PgNode, SiftError> {
    summary::deparse_planning(a, b, value0 != 0)
}
pub fn relabel(a: PgRef<'_, sys::Node>) -> Result<PgRef<'_, sys::Node>, SiftError> {
    let expr = pg::relabel(crate::pg::opt_abi(Some(a)), 25, -1, 100, 2)?;
    unsafe { planner::live(expr) }
}
pub fn target_entry(a: PgRef<'_, sys::Node>, value0: u64) -> Result<*mut PgNode, SiftError> {
    pg::target_entry(a.as_ptr().cast(), value0 as i64, ptr::null_mut(), 0, 0)
}
pub fn cat_ap_deparse(a: NodeOpt<'_>, b: u64) -> Result<*mut PgNode, SiftError> {
    pg::deparse(a.as_ptr(), b, 0, 0)
}
pub fn index_close(a: *mut PgNode, lock: sift_pg_base::pg::LockMode) -> Result<(), SiftError> {
    pg::index_close(a, lock)?;
    Ok(())
}
pub fn tle_by_resno(a: *mut PgNode, b: u64) -> Result<*mut PgNode, SiftError> {
    Ok(pg::ast_tle_by_resno(a, b as i64))
}
pub fn eval_const(a: NodeOpt<'_>, b: u64) -> Result<u64, SiftError> {
    Ok(cat_ops::eval_const(a, b)?)
}
pub fn scope_methods() -> Option<PgRef<'static, sift_pg_sys::pg::CustomPathMethods>> {
    // SAFETY: PostgreSQL's method table is static.
    unsafe { PgRef::from_raw(&raw const crate::plan::scope::pg_leaf::sift_agg_scope_path_methods) }
}
pub fn postgres_path(
    a: NodeOpt<'_>,
    value0: NodeOpt<'_>,
    value1: NodeOpt<'_>,
    value2: NodeOpt<'_>,
    value3: NodeOpt<'_>,
    value4: u64,
) -> Result<*mut PgNode, SiftError> {
    Ok(pg::postgres_path(a, value0, value1, value2, value3, f64::from_bits(value4))?)
}
pub fn sort_path(
    a: *mut PgNode,
    value0: *mut PgNode,
    value1: u64,
    value2: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    pg::sort_path(a, value0, u2p(value1), value2, -1.0)
}
pub fn add_path(a: *mut PgNode, value0: *mut PgNode) -> Result<(), SiftError> {
    pg::add_path(a, value0)?;
    Ok(())
}
pub fn relation_close(a: *mut PgNode) -> Result<(), SiftError> {
    pg::relation_close(a, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    Ok(())
}
pub fn source_enter(a: NodeOpt<'_>, value0: u64, value1: NodeOpt<'_>) -> Result<(), SiftError> {
    cat_ops::source_enter(a, value0, value1)?;
    Ok(())
}
