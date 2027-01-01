#[cfg(feature = "host-pg")]
pub mod tail;
pub use super::cat_walk::Rewrite;
use super::cat_walk::match_lax_jsonpath_filter;
use super::{cat_ops, u2p};
use crate::pg::NodeOpt;
use crate::plan::host::client::{fd_set, fd_set_ptr, field_pointer};
use crate::plan::host::fields::*;
use crate::plan::host::inlines::{host_op, new_node};
use crate::plan::host::pg;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::scope::summary;
use core::ptr;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};

use sift_host::SiftError;
pub fn make_var(a: u64, value0: u64, value1: u64, value2: u64, value4: u64) -> Result<*mut PgNode, SiftError> {
    let v = pg::make_var(a, value4 as i64, value0, i64::from(value1 as i32), value2, 0)?;

    Ok(v)
}
pub fn nulltest_arg_fields(a: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    let nt = new_node(9, [(FD_NULLTEST_ARG, (a) as usize as u64), (FD_NULLTEST_NULLTESTTYPE, u64::from(1 != 0))])?;
    Ok(nt)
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
pub fn source_open(a: u64, value0: u64) -> Result<*mut PgNode, SiftError> {
    let mut ap = crate::plan::host::operations::ApUnnestPlan::default();

    {
        host_op!(ap, unnest_plan, u = [12, 15, a], i = [i64::from(value0 != 0)])?;
        Ok(ap.root.cast())
    }
}
pub fn source_close(a: *mut PgNode, value0: u64) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApUnnestPlan::default();

    {
        host_op!(ap, unnest_plan, u = [4], p = [a], i = [i64::from(value0 != 0)])?;
    }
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
pub fn empty_target() -> Result<*mut PgNode, SiftError> {
    pg::empty_target()
}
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
pub fn boolean_node(a: u64) -> Result<*mut PgNode, SiftError> {
    pg::boolean_node(a)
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
pub fn add_column(a: *mut PgNode, value0: *mut PgNode) -> Result<(), SiftError> {
    pg::add_column(a, value0, 0)?;
    Ok(())
}
pub fn cost_target(a: *mut PgNode, value0: *mut PgNode) -> Result<(), SiftError> {
    pg::cost_target(a, value0)?;
    Ok(())
}
pub fn project_path(
    a: *mut PgNode,
    value0: *mut PgNode,
    value1: u64,
    value2: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    pg::project_path(a, value0, u2p(value1), value2)
}
pub fn deparse(a: *mut PgNode, value0: u64, value1: u64) -> Result<*mut PgNode, SiftError> {
    pg::deparse(a, value0, u64::from(value1 != 0), 0)
}
pub fn deparse_planning(a: *mut PgNode, b: *mut PgNode, value0: u64) -> Result<*mut PgNode, SiftError> {
    summary::deparse_planning(a, b, value0 != 0)
}
pub fn relabel(a: NodeOpt<'_>, value1: u64) -> Result<*mut PgNode, SiftError> {
    pg::relabel(a, 25, i64::from(value1 as i32), 100, 2)
}
pub fn target_entry(a: *mut PgNode, value0: u64) -> Result<*mut PgNode, SiftError> {
    pg::target_entry(a, value0 as i64, ptr::null_mut(), 0, 0)
}
pub fn single_rel_query(a: *mut PgNode, value0: *mut PgNode, value1: u64) -> Result<*mut PgNode, SiftError> {
    checks::single_rel_query(a, value0, value1)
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
pub fn join_rel(a: *mut PgNode, value0: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    pg::join_rel(a, value0)
}
pub fn scope_methods() -> Option<PgRef<'static, sift_pg_sys::pg::CustomPathMethods>> {
    // SAFETY: PostgreSQL's method table is static.
    unsafe { PgRef::from_raw(&raw const crate::plan::scope::pg_leaf::sift_agg_scope_path_methods) }
}
pub fn target_from_list(a: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    pg::target_from_list(a)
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
pub fn set_reloptinfo_pathlist(a: *mut PgNode, value0: *mut PgNode) -> Result<(), SiftError> {
    fd_set_ptr(a, FD_RELOPTINFO_PATHLIST, value0);
    Ok(())
}
pub fn copy_path(a: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    pg::copy_path(a)
}
pub fn copy_target(a: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    pg::copy_target(a)
}
pub fn relation_close(a: *mut PgNode) -> Result<(), SiftError> {
    pg::relation_close(a, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    Ok(())
}
pub fn source_enter(a: NodeOpt<'_>, value0: u64, value1: NodeOpt<'_>) -> Result<(), SiftError> {
    cat_ops::source_enter(a, value0, value1)?;
    Ok(())
}
pub fn unique_path(
    a: *mut PgNode,
    value0: *mut PgNode,
    value1: *mut PgNode,
    value2: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    pg::unique_path(a, value0, value1, value2)
}
