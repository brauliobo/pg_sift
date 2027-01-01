//! The checks of an expression or query for callers that hold PostgreSQL pointers.

use super::key_rels::{Expr, Root, raw};
use super::native;
use super::raise::{self, Query, RaiseFlags, RaiseWalk, outputs, refs, rls, support};
use crate::ile::leaf;
use crate::ile_pg_entry;
use crate::pg::{NodeOpt, PlanRootOpt};
use crate::plan::consts::AGG_CMP_NE;
use core::ffi::c_int;
use core::ptr;
use sift_abi::pg::BTEQUAL_STRATEGY_NUMBER;
use sift_abi::{HostIndexOptInfo, HostPlannerInfo, HostRelOptInfo, PgList, PgNode};
use sift_host::SiftError;
use sift_pg_agg_exec::shared::fields;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::planner;
use sift_pg_base::pg::tree::finds;
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::Node;
use sift_pg_sys::pg::{self as sys, ParamKind};

pub(crate) use super::raise::{init_plan_of, planned_as, rls::RlsPlanScope};
pub(crate) use outputs::{sort_raises, sorts_raise};

const BTEQUALIMAGE_PROC: u64 = 4;

type Found = Result<bool, SiftError>;

/// The pointers that the planner and our callers hold are null or live nodes of the type that their name tells.
fn borrow<'a, T, U>(pointer: *const T) -> Option<PgRef<'a, U>> {
    // SAFETY: every caller gives a node of the planner for the length of the call.
    unsafe { PgRef::from_raw(pointer.cast()) }
}
fn list<'a>(items: *const PgList) -> PgListRef<'a, Node> {
    borrow::<_, Node>(items).and_then(PgRef::list).unwrap_or(PgListRef::NIL)
}
fn expr<'a>(node: *const PgNode) -> Expr<'a> {
    borrow(node)
}
fn query<'a>(node: *const PgNode) -> Result<Query<'a>, SiftError> {
    borrow(node).ok_or_else(|| SiftError::invariant("a check has a query"))
}
fn root<'a>(root: *const HostPlannerInfo) -> Result<Root<'a>, SiftError> {
    borrow(root).ok_or_else(|| SiftError::invariant("a check has the state of the planner"))
}
fn as_query(node: Expr<'_>) -> Option<Query<'_>> {
    node.and_then(PgRef::cast)
}

/* Row security */

pub unsafe extern "C" fn agg_query_has_rls(root: *mut HostPlannerInfo) -> bool {
    ile_pg_entry!(true, { query_has_rls_root_impl(borrow(root)) })
}
pub fn query_has_rls_root_impl(root: Option<PgRef<'_, sys::PlannerInfo>>) -> Found {
    let query = root.and_then(PgRef::<sys::PlannerInfo>::parse);
    query.map_or(Ok(true), rls::query_is_secured)
}
pub(crate) fn query_reads_rls_impl(node: *const PgNode) -> Found {
    borrow(node).map_or(Ok(false), rls::query_is_secured)
}
pub fn agg_query_reads_rls(node: NodeOpt<'_>) -> bool {
    ile_pg_entry!(true, { query_reads_rls_impl(node.as_ptr()) })
}
pub fn rte_has_rls_impl(node: *const PgNode, entry: *const PgNode, invoker_too: bool) -> Found {
    borrow(entry).map_or(Ok(true), |entry| rls::is_secured(query(node)?, entry, invoker_too))
}
pub fn root_rte_has_rls_impl(root: Option<PgRef<'_, sys::PlannerInfo>>, entry: *const PgNode) -> Found {
    borrow(entry).map_or(Ok(true), |entry| rls::root_is_secured(root, entry))
}
pub fn rel_security_ok_impl(planner: *mut HostPlannerInfo, rel: *mut HostRelOptInfo) -> Found {
    borrow(rel).map_or(Ok(false), |rel| rls::is_open(root(planner)?, rel))
}
pub unsafe extern "C" fn agg_rel_security_ok(root: *mut HostPlannerInfo, rel: *mut HostRelOptInfo) -> bool {
    ile_pg_entry!(false, { rel_security_ok_impl(root, rel) })
}
pub(crate) fn relid_has_rls_impl(relid: u32) -> Found {
    rls::relation_has_policies(relid)
}
pub unsafe extern "C" fn agg_relid_has_rls(relid: u32) -> bool {
    ile_pg_entry!(true, { relid_has_rls_impl(relid) })
}

/* Sorts, windows and aggregates */

pub fn sort_raises_impl(clauses: *mut PgList, targets: *mut PgList) -> Found {
    outputs::sort_raises(list(clauses), list(targets))
}
pub unsafe extern "C" fn agg_sort_raises(clauses: *mut PgList, targets: *mut PgList) -> bool {
    ile_pg_entry!(true, { sort_raises_impl(clauses, targets) })
}
pub unsafe extern "C" fn agg_window_frame_raises(options: c_int, start: Expr<'_>, end: Expr<'_>) -> bool {
    ile_pg_entry!(true, { outputs::frame_raises(options, [start, end]) })
}
pub fn query_sorts_raise_impl(node: *const PgNode) -> Found {
    outputs::sorts_raise(query(node)?)
}
pub fn limit_raises_impl(limit: *mut PgNode) -> Found {
    outputs::limit_raises(expr(limit))
}
pub fn query_one_row_impl(node: *const PgNode) -> Found {
    Ok(outputs::gives_one_row(query(node)?))
}
pub fn aggref_raises_impl(call: *const PgNode) -> Found {
    expr(call).and_then(PgRef::cast).map_or(Ok(false), |call| outputs::aggregate_raises(call, false))
}
pub unsafe extern "C" fn agg_aggref_raises(call: *const PgNode) -> bool {
    ile_pg_entry!(true, { aggref_raises_impl(call) })
}
pub unsafe fn agg_aggref_trans_raises(call: *const PgNode) -> Found {
    expr(call).and_then(PgRef::cast).map_or(Ok(false), |call| outputs::aggregate_raises(call, true))
}

/* Comparisons */

pub(crate) fn type_user_compared_impl(kind: u32) -> Found {
    support::is_user_compared(kind)
}
pub unsafe extern "C" fn agg_type_user_compared(kind: u32) -> bool {
    ile_pg_entry!(true, { type_user_compared_impl(kind) })
}
pub(crate) fn btree_pair_user_proc_impl(family: u32, left: u32, right: u32) -> Found {
    support::joins_by_user(family, left, right)
}
pub fn query_derives_raising_impl(node: *const PgNode) -> Found {
    support::derives_raising(query(node)?)
}
pub unsafe extern "C" fn agg_type_equal_image(kind: u32, collation: u32) -> bool {
    ile_pg_entry!(false, { type_equal_image_impl(kind, collation) })
}
pub(crate) fn type_equal_image_impl(kind: u32, collation: u32) -> Found {
    let [family, input, ..] = native::type_cache_raw(u64::from(kind))?;
    if family == 0 {
        return Ok(false);
    }
    let function = leaf::family_proc(family, input, input, BTEQUALIMAGE_PROC)?;
    Ok(function != 0 && native::predicate_bool(function, u64::from(collation), input)?)
}
pub(crate) fn op_strategy_impl(operator: u32, kind: u32) -> Result<c_int, SiftError> {
    let family = native::type_cache_raw(u64::from(kind))?[0];
    if family == 0 {
        return Ok(0);
    }
    if native::family_contains_bool(u64::from(operator), family)? {
        return Ok(native_ast::strategy(operator, family as u32)? as i32);
    }
    let negator = native_ast::negator(operator)? as u32;
    let negates = negator != 0 && native_ast::strategy(negator, family as u32)? as i32 == BTEQUAL_STRATEGY_NUMBER;
    Ok(if negates { AGG_CMP_NE } else { 0 })
}
pub unsafe extern "C" fn agg_op_strategy(operator: u32, kind: u32) -> c_int {
    ile_pg_entry!(0, { op_strategy_impl(operator, kind) })
}
pub fn index_complete_impl(index: Option<PgRef<'_, sys::IndexOptInfo>>) -> Found {
    let words = fields::index(index.as_ptr().cast());
    Ok(words[0] == 0 && (words[1] == 0 || words[2] != 0))
}
pub unsafe extern "C" fn agg_index_complete(index: Option<PgRef<'_, sys::IndexOptInfo>>) -> bool {
    ile_pg_entry!(false, { index_complete_impl(index) })
}
pub(crate) fn index_col_impl(index: Option<PgRef<'_, sys::IndexOptInfo>>, column: i16) -> i32 {
    let words = fields::index(index.as_ptr().cast());
    // SAFETY: the words give the keys of the index and their number.
    let keys = unsafe { crate::ile::pg::index_opt_keys(words[4], words[3] as usize) };
    let at = keys.iter().position(|&key| key == i32::from(column)).filter(|_| column > 0);
    at.map_or(-1, |at| at as i32)
}
pub unsafe extern "C" fn agg_index_col(index: *const HostIndexOptInfo, column: i16) -> c_int {
    index_col_impl(borrow(index), column)
}

/* What an expression reads */

pub(crate) fn node_has_extern_param_impl(node: Option<PgRef<'_, sys::Node>>) -> Found {
    refs::has_param(node, Some(ParamKind::PARAM_EXTERN), false)
}
pub unsafe extern "C" fn agg_node_has_extern_param(node: Option<PgRef<'_, sys::Node>>) -> bool {
    ile_pg_entry!(false, { node_has_extern_param_impl(node) })
}
pub(crate) fn query_has_extern_param_impl(node: *const PgNode) -> Found {
    refs::has_param(expr(node), Some(ParamKind::PARAM_EXTERN), true)
}
pub unsafe extern "C" fn agg_query_has_extern_param(node: *const PgNode) -> bool {
    ile_pg_entry!(false, { query_has_extern_param_impl(node) })
}
pub(crate) fn node_has_exec_param_impl(node: *const PgNode) -> Found {
    refs::has_param(expr(node), Some(ParamKind::PARAM_EXEC), false)
}
pub unsafe extern "C" fn agg_node_has_exec_param(node: *const PgNode) -> bool {
    ile_pg_entry!(false, { node_has_exec_param_impl(node) })
}
pub fn has_any_param_impl(node: *const PgNode) -> Found {
    refs::has_param(expr(node), None, false)
}
pub unsafe extern "C" fn agg_node_has_param(node: *const PgNode) -> bool {
    ile_pg_entry!(false, { has_any_param_impl(node) })
}
pub(crate) fn node_alone_impl(node: *mut PgNode) -> Found {
    refs::stands_alone(expr(node))
}
pub unsafe extern "C" fn agg_node_alone(node: *mut PgNode) -> bool {
    ile_pg_entry!(false, { node_alone_impl(node) })
}
pub(crate) fn node_nonstrict_impl(node: *mut PgNode) -> Found {
    refs::is_nonstrict(expr(node))
}
pub(crate) fn node_null_on_null_impl(node: Option<PgRef<'_, sys::Node>>) -> Found {
    refs::is_null_on_null(node)
}
pub unsafe extern "C" fn agg_node_null_on_null(node: Option<PgRef<'_, sys::Node>>) -> bool {
    ile_pg_entry!(false, { node_null_on_null_impl(node) })
}
pub fn outer_refs_node_impl(node: *const PgNode, depth: c_int) -> Found {
    expr(node).map_or(Ok(false), |node| refs::has_outer_refs(None, depth.max(0) as u32, node))
}
pub(crate) fn query_outer_refs_impl(node: NodeOpt<'_>) -> Found {
    borrow(node.as_ptr()).map_or(Ok(false), |query| refs::query_has_outer_refs(None, query))
}
pub unsafe fn agg_query_has_outer_refs(node: NodeOpt<'_>) -> bool {
    ile_pg_entry!(false, { query_outer_refs_impl(node) })
}
pub(crate) fn planned_query_has_outer_refs_impl(planner: *mut HostPlannerInfo) -> Found {
    let root = root(planner)?;
    root.parse().map_or(Ok(false), |query| refs::query_has_outer_refs(Some(root), query))
}

/* Subplans */

pub fn initplan_of_impl(
    planner: *mut HostPlannerInfo,
    param: Option<PgRef<'_, sys::Param>>,
) -> Result<*mut PgNode, SiftError> {
    let Some(param) = param else { return Ok(ptr::null_mut()) };
    Ok(raw(raise::init_plan_of(root(planner)?, param).map(PgRef::node)))
}
pub unsafe fn initplan_of(root: PlanRootOpt<'_>, param: NodeOpt<'_>) -> *mut PgNode {
    ile_pg_entry!(ptr::null_mut(), { initplan_of_impl(root.as_ptr(), crate::pg::tagged(param).and_then(PgRef::cast)) })
}
pub fn initplan_ok_impl(planner: *mut HostPlannerInfo, param: Option<PgRef<'_, sys::Param>>) -> Found {
    let Some(param) = param else { return Ok(false) };
    let root = root(planner)?;
    raise::init_plan_of(root, param).map_or(Ok(false), |plan| raise::init_plan_is_quiet(root, plan))
}
pub unsafe extern "C" fn initplan_ok(root: *mut HostPlannerInfo, param: Option<PgRef<'_, sys::Param>>) -> bool {
    ile_pg_entry!(false, { initplan_ok_impl(root, param) })
}
pub(crate) fn subplan_ok_impl(planner: *mut HostPlannerInfo, plan: Option<PgRef<'_, sys::SubPlan>>) -> Found {
    plan.map_or(Ok(false), |plan| raise::hashed_plan_is_quiet(root(planner)?, plan))
}
pub(crate) use super::raise::hashed_plan_is_quiet;

pub(crate) fn lookup_alternative<'a>(
    root: Root<'_>,
    choices: PgRef<'a, sys::AlternativeSubPlan>,
) -> Result<Option<PgRef<'a, sys::SubPlan>>, SiftError> {
    for plan in choices.subplans().of::<sys::SubPlan>() {
        if hashed_plan_is_quiet(root, plan)? {
            return Ok(Some(plan));
        }
    }
    Ok(None)
}

/* What may raise */

pub unsafe fn agg_inner_quals(from: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    Ok(raw(raise::inner_quals(expr(from.as_ptr()))?))
}
pub fn rte_raises_itself_impl(entry: *const PgNode) -> Found {
    borrow::<_, sys::RangeTblEntry>(entry).map_or(Ok(false), raise::entry_raises_itself)
}
pub unsafe extern "C" fn agg_rte_raises_itself(entry: *const PgNode) -> bool {
    ile_pg_entry!(true, { rte_raises_itself_impl(entry) })
}
pub fn node_raises_itself_impl(node: Option<PgRef<'_, sys::Node>>) -> Found {
    node.map_or(Ok(false), raise::node_raises_itself)
}
pub fn node_may_raise_impl(node: *mut PgNode) -> Found {
    RaiseWalk::default().answer(expr(node))
}
pub unsafe extern "C" fn agg_node_may_raise(node: *mut PgNode) -> bool {
    ile_pg_entry!(true, { node_may_raise_impl(node) })
}
pub(crate) fn unplanned_node_may_raise_impl(node: *mut PgNode) -> Found {
    let flags = RaiseFlags { unplanned: true, ..RaiseFlags::default() };
    RaiseWalk { flags, ..RaiseWalk::default() }.answer(expr(node))
}
pub unsafe extern "C" fn agg_unplanned_node_may_raise(node: *mut PgNode) -> bool {
    ile_pg_entry!(true, { unplanned_node_may_raise_impl(node) })
}
pub(crate) fn node_quiet_impl(node: *mut PgNode) -> Found {
    let node = expr(node);
    Ok(!planner::is_volatile(node)? && !planner::has_subplans(node)? && !RaiseWalk::default().answer(node)?)
}
pub unsafe extern "C" fn agg_node_quiet(node: *mut PgNode) -> bool {
    ile_pg_entry!(false, { node_quiet_impl(node) })
}
pub fn rinfos_may_raise_impl(clauses: *const PgList) -> Found {
    for clause in list(clauses).of::<sys::RestrictInfo>().filter(|clause| !clause.pseudoconstant()) {
        if RaiseWalk::default().answer(clause.clause())? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn query_qual_may_raise_impl(of: *mut PgNode, node: *mut PgNode) -> Found {
    RaiseWalk::of_query(query(of)?).answer(expr(node))
}
/// `node` runs for the rows that the WHERE clause of the query keeps.
pub fn query_expr_may_raise_impl(of: *mut PgNode, node: *mut PgNode) -> Found {
    expr_raises(query(of)?, expr(node))
}
fn expr_raises<'a>(query: Query<'a>, node: Expr<'a>) -> Found {
    let quals = raise::query_quals(query)?;
    RaiseWalk { quals, base_queries: 1, ..RaiseWalk::of_query(query) }.answer(node)
}
/// `node` is no longer computed when a plan of ours replaces the query.
pub unsafe fn agg_query_dropped_may_raise(of: NodeOpt<'_>, node: NodeOpt<'_>) -> Found {
    let flags = RaiseFlags { unrun: true, unplanned: true, ..RaiseFlags::default() };
    RaiseWalk { flags, ..RaiseWalk::of_query(query(of.as_ptr())?) }.answer(expr(node.as_ptr()))
}
pub fn query_aggs_may_raise_impl(of: *mut PgNode) -> Found {
    query_aggregates_raise(query(of)?)
}
pub(crate) fn query_aggregates_raise(query: Query<'_>) -> Found {
    let mut raises = |node: PgRef<'_, Node>| {
        node.cast::<sys::Aggref>().map(|call| expr_raises(query, Some(call.node()))).transpose()
    };
    Ok(finds(query.target_list().node(), false, &mut raises)? || finds(query.having_qual(), false, &mut raises)?)
}

fn cte_walk<'a>(quiet: *const PgList) -> RaiseWalk<'a> {
    let flags = RaiseFlags { outer_ctes: true, ..RaiseFlags::default() };
    RaiseWalk { flags, quiet_ctes: list(quiet).iter().flatten().collect(), ..RaiseWalk::default() }
}
pub(crate) fn cte_query_may_raise_impl(node: NodeOpt<'_>) -> Found {
    cte_walk(ptr::null()).answer(expr(node.as_ptr()))
}
pub(crate) fn cte_query_may_raise_except_impl(node: NodeOpt<'_>, quiet: *const PgList) -> Found {
    cte_walk(quiet).answer(expr(node.as_ptr()))
}
/// `node` is part of the body of a CTE, below the queries `outer`, or that body itself.
pub(crate) fn cte_body_expr_may_raise_stack_impl(
    outer: *const PgList,
    body: *mut PgNode,
    node: *mut PgNode,
    quiet: *const PgList,
    use_quals: bool,
) -> Found {
    let node = expr(node);
    let is_query = as_query(node).is_some();
    let body = borrow(body).filter(|_| !is_query);
    let queries: Vec<_> = list(outer).of::<sys::Query>().chain(body).collect();
    let quals = body.filter(|_| use_quals).map_or(Ok(None), raise::query_quals)?;
    let base_queries = queries.len() + usize::from(is_query);
    let quiet_ctes = list(quiet).iter().flatten().collect();
    RaiseWalk { quals, base_queries, queries, quiet_ctes, ..RaiseWalk::default() }.answer(node)
}

/// `node` runs in the planned query for rows for which `quals` holds.
pub fn planned_expr_may_raise_after_impl(
    planner: *mut HostPlannerInfo,
    node: *mut PgNode,
    quals: *mut PgNode,
) -> Found {
    RaiseWalk { quals: expr(quals), base_queries: 1, ..RaiseWalk::planned(root(planner)?) }.answer(expr(node))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_planned_qual_may_raise(root: *mut HostPlannerInfo, node: *mut PgNode) -> bool {
    ile_pg_entry!(true, { planned_expr_may_raise_after_impl(root, node, ptr::null_mut()) })
}
pub fn planned_expr_may_raise_impl(planner: *mut HostPlannerInfo, node: *mut PgNode) -> Found {
    planned_expression_raises(root(planner)?, expr(node))
}
pub(crate) fn planned_expression_raises(planner: Root<'_>, node: Expr<'_>) -> Found {
    let quals = planner.parse().and_then(|q| q.jointree()).and_then(|tree| tree.quals());
    RaiseWalk { quals, base_queries: 1, ..RaiseWalk::planned(planner) }.answer(node)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_planned_expr_may_raise(root: *mut HostPlannerInfo, node: *mut PgNode) -> bool {
    ile_pg_entry!(true, { planned_expr_may_raise_impl(root, node) })
}
pub(crate) fn planned_rinfos_may_raise_impl(planner: *mut HostPlannerInfo, clauses: *const PgList) -> Found {
    planned_clauses_raise(root(planner)?, list(clauses))
}
pub(crate) fn planned_clauses_raise(planner: Root<'_>, clauses: PgListRef<'_, Node>) -> Found {
    let walk = RaiseWalk { base_queries: 1, ..RaiseWalk::planned(planner) };
    for clause in clauses.of::<sys::RestrictInfo>().filter(|clause| !clause.pseudoconstant()) {
        if walk.clone().answer(clause.clause())? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub unsafe extern "C" fn agg_planned_rinfos_may_raise(root: *mut HostPlannerInfo, clauses: *const PgList) -> bool {
    ile_pg_entry!(true, { planned_rinfos_may_raise_impl(root, clauses) })
}
fn virtual_walk<'a>(planner: *mut HostPlannerInfo) -> RaiseWalk<'a> {
    let walk = borrow(planner).map_or_else(RaiseWalk::default, RaiseWalk::planned);
    RaiseWalk { flags: RaiseFlags { virtual_top: true, ..RaiseFlags::default() }, ..walk }
}
/// The columns of `node` are those of a relation that the planner made for the query.
pub(crate) fn planned_virtual_expr_may_raise_after_impl(
    planner: *mut HostPlannerInfo,
    node: NodeOpt<'_>,
    quals: *mut PgNode,
) -> Found {
    RaiseWalk { quals: expr(quals), base_queries: 1, ..virtual_walk(planner) }.answer(expr(node.as_ptr()))
}
pub(crate) fn planned_virtual_opt_impl(
    planner: *mut HostPlannerInfo,
    node: *mut PgNode,
    ignore_bc_trunc: bool,
) -> Found {
    let mut walk = virtual_walk(planner);
    walk.flags.ignore_bc_trunc = ignore_bc_trunc;
    walk.answer(expr(node))
}
pub unsafe extern "C" fn agg_planned_virtual_expr_may_raise_opt(
    root: *mut HostPlannerInfo,
    node: *mut PgNode,
    ignore_bc_trunc: bool,
) -> bool {
    ile_pg_entry!(true, { planned_virtual_opt_impl(root, node, ignore_bc_trunc) })
}
pub(crate) fn planned_dim_may_raise_impl(planner: *mut HostPlannerInfo, node: *mut PgNode) -> Found {
    let flags = RaiseFlags { unrun: true, ..RaiseFlags::default() };
    RaiseWalk { flags, ..RaiseWalk::planned(root(planner)?) }.answer(expr(node))
}
pub fn agg_planned_dim_may_raise(root: *mut HostPlannerInfo, node: *mut PgNode) -> bool {
    ile_pg_entry!(true, { planned_dim_may_raise_impl(root, node) })
}
pub fn planned_query_may_raise_impl(planner: *mut HostPlannerInfo) -> Found {
    RaiseWalk::planned_query_raises(root(planner)?)
}
pub fn planned_support_call_may_raise_impl(
    planner: *mut HostPlannerInfo,
    function: u32,
    args: *mut PgNode,
    result: u32,
    collation: u32,
) -> Found {
    let mut walk = RaiseWalk { inits: None, ..RaiseWalk::planned(root(planner)?) };
    walk.support_raises(function, list(args.cast()), result, collation)
}
