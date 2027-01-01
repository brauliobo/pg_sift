use sift_pg_base::pg::planner;
use sift_pg_sys::pg as sys;
#[cfg(feature = "host-pg")]
pub mod tail;
pub use super::cat_walk::Rewrite;
use super::cat_walk::match_lax_jsonpath_filter;
use super::{cat_ops, u2p};
use crate::pg::{NodeOpt, opt_abi};

use crate::plan::host::fields::*;
use crate::plan::host::inlines::new_node;
use crate::plan::host::pg;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::scope::summary;
use core::ptr;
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
pub fn not_null(arg: PgRef<'_, sys::Node>) -> Result<PgRef<'_, sys::Node>, SiftError> {
    let test = new_node(9, [(FD_NULLTEST_ARG, crate::pg::p2u(arg.as_ptr())), (FD_NULLTEST_NULLTESTTYPE, 1)])?;
    unsafe { planner::live(test.as_ptr()) }
}
pub fn set_path_costs(path: PgRef<'_, sys::Path>, startup: f64, total: f64, parallel_safe: bool) {
    unsafe {
        (*path.as_ptr()).startup_cost = startup;
        (*path.as_ptr()).total_cost = total;
        (*path.as_ptr()).parallel_safe = parallel_safe;
    }
}
pub fn set_path_pathkeys_fields(a: NodeOpt<'_>, value0: u64, value1: u64, value2: u64) -> Result<(), SiftError> {
    let Some(a) = a else { return Ok(()) };
    if let Some(dest) = unsafe { a.as_ptr().cast::<pg_type::CustomPath>().as_mut() } {
        dest.path.pathkeys = crate::pg::u64_ptr(value0);
        dest.custom_paths = crate::pg::u64_ptr(value1);
        dest.custom_private = crate::pg::u64_ptr(value2);
    }
    Ok(())
}
pub fn set_plan_targetlist_fields<'p>(
    a: u64,
    value0: NodeOpt<'p>,
    value1: NodeOpt<'p>,
    value2: u64,
    value3: u64,
    value4: u64,
    value5: u64,
    value6: u64,
    value7: NodeOpt<'_>,
    value8: u64,
) -> Result<PgRef<'p, sys::CustomScan>, SiftError> {
    let cs = new_node(
        22,
        [
            (FD_PLAN_TARGETLIST, (value0.as_ptr()) as usize as u64),
            (FD_SCAN_SCANRELID, 0),
            (FD_CUSTOMSCAN_FLAGS, a & 0xFFFF_FFFF),
            (FD_PLAN_PARALLEL_SAFE, u64::from(value8 != 0)),
        ],
    )?
    .as_ptr();
    if let Some(dest) = unsafe { cs.cast::<pg_type::CustomScan>().as_mut() } {
        dest.custom_plans = value1.as_ptr().cast();
        dest.custom_private = crate::pg::u64_ptr(value2);
        dest.custom_scan_tlist = crate::pg::u64_ptr(value3);
        dest.scan.plan.qual = crate::pg::u64_ptr(value4);
        dest.custom_exprs = crate::pg::u64_ptr(value5);
        dest.scan.plan.lefttree = crate::pg::u64_ptr(value6);
        dest.methods = value7.as_ptr().cast();
    }
    unsafe { planner::live(cs) }
}
pub fn append_oid(root: PgRef<'_, sys::PlannerInfo>, oid: u64) -> Result<(), SiftError> {
    let glob = root.glob().ok_or_else(|| SiftError::invariant("missing planner global"))?;
    let oids = pg::append_oid(glob.relation_oids().as_ptr().cast(), oid)?;
    unsafe { (*glob.as_ptr()).relationOids = oids.cast() };
    Ok(())
}
pub fn sort_expression(clause: u64, query: super::Query<'_>) -> Result<Option<PgRef<'_, sys::Node>>, SiftError> {
    let targets = query.map_or_else(Default::default, |query| query.target_list());
    let expr = pg::sort_expression(u2p(clause), targets.as_ptr().cast())?;
    Ok(unsafe { PgRef::from_raw(expr.cast()) })
}
pub fn walk_expr_children(a: u64) -> Result<u64, SiftError> {
    Ok((pg::walk_expr_children(u2p(a))?) as usize as u64)
}
pub fn make_integer(a: u64) -> Result<u64, SiftError> {
    Ok((pg::make_integer(a as i64)?) as usize as u64)
}
pub(crate) use checks::single_rel_query;
pub(crate) use pg::{boolean_node, copy_path, copy_target, join_rel, target_from_list, unique_path};
pub fn make_const<'p>(
    a: u64,
    value0: u64,
    value1: u64,
    value2: u64,
    value4: u64,
    value5: u64,
) -> Result<PgRef<'p, sys::Node>, SiftError> {
    let node = pg::make_const(a, i64::from(value5 as i32), value0, value1 as i64, value2, 0, u64::from(value4 != 0))?;
    unsafe { planner::live(node) }
}
pub fn null_const(a: u64, value0: u64, value1: u64) -> Result<u64, SiftError> {
    Ok((pg::null_const(a, i64::from(value0 as i32), value1)?) as usize as u64)
}
pub fn change_vars(a: u64, b: u64, value0: u64) -> Result<(), SiftError> {
    pg::ast_change_vars(u2p(a), b, value0, 0)?;
    Ok(())
}
pub fn make_string(text: &core::ffi::CStr) -> Result<u64, SiftError> {
    Ok(crate::pg::p2u(pg::make_string(text.as_ptr().cast_mut().cast(), 1)?))
}
pub fn string_node(text: &str) -> Result<u64, SiftError> {
    let text = std::ffi::CString::new(text).map_err(|_| SiftError::invariant("zero byte in scope string"))?;
    make_string(&text)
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
pub fn deparse(expr: Option<PgRef<'_, sys::Node>>, rel: u32, prefix: bool) -> Result<String, SiftError> {
    let text = pg::deparse(opt_abi(expr).as_ptr(), rel.into(), prefix.into(), 0)?;
    Ok(unsafe { crate::guard::cstr_or_empty(text.cast()) }.to_owned())
}
pub fn deparse_planning(
    root: PgRef<'_, sys::PlannerInfo>,
    expr: Option<PgRef<'_, sys::Node>>,
    prefix: bool,
) -> Result<String, SiftError> {
    let text = summary::deparse_planning(root.as_ptr().cast(), opt_abi(expr).as_ptr(), prefix)?;
    Ok(unsafe { crate::guard::cstr_or_empty(text.cast()) }.to_owned())
}
pub fn relabel(a: PgRef<'_, sys::Node>) -> Result<PgRef<'_, sys::Node>, SiftError> {
    let expr = pg::relabel(opt_abi(Some(a)), 25, -1, 100, 2)?;
    unsafe { planner::live(expr) }
}
pub fn target_entry(expr: PgRef<'_, sys::Node>, resno: i16) -> Result<PgRef<'_, sys::TargetEntry>, SiftError> {
    let entry = pg::target_entry(expr.as_ptr().cast(), i64::from(resno), ptr::null_mut(), 0, 0)?;
    unsafe { planner::live(entry) }
}
pub fn eval_const(a: NodeOpt<'_>, b: u64) -> Result<u64, SiftError> {
    Ok(cat_ops::eval_const(a, b)?)
}
pub fn scope_methods() -> Option<PgRef<'static, sift_pg_sys::pg::CustomPathMethods>> {
    // SAFETY: PostgreSQL's method table is static.
    unsafe { PgRef::from_raw(&raw const crate::plan::scope::pg_leaf::sift_agg_scope_path_methods) }
}
pub fn postgres_path<'p>(
    root: PgRef<'p, sys::PlannerInfo>,
    input: PgRef<'_, sys::RelOptInfo>,
    output: NodeOpt<'_>,
    target: NodeOpt<'_>,
    having: NodeOpt<'_>,
    groups: f64,
) -> Result<Option<PgRef<'p, sys::Path>>, SiftError> {
    let path = pg::postgres_path(opt_abi(Some(root)), opt_abi(Some(input)), output, target, having, groups)?;
    Ok(unsafe { PgRef::from_raw(path.cast()) })
}
pub fn sort_path<'p>(
    root: PgRef<'p, sys::PlannerInfo>,
    output: NodeOpt<'_>,
    path: Option<PgRef<'_, sys::Path>>,
    keys: sift_pg_base::pg::borrow::PgListRef<'_, sys::Node>,
) -> Result<PgRef<'p, sys::Path>, SiftError> {
    let path = pg::sort_path(root.as_ptr().cast(), output.as_ptr(), path.as_ptr().cast(), keys.as_ptr().cast(), -1.0)?;
    unsafe { planner::live(path) }
}

use sift_pg_sys::pg as pg_type;
