//! The checks of an expression or query for callers that hold PostgreSQL pointers.

use super::key_rels::{Expr, Root};
use super::native;
use super::raise::{self, Query, RaiseFlags, RaiseWalk, outputs, refs, rls, support};
use crate::ile::leaf;
use crate::ile_pg_entry;
use crate::pg::NodeOpt;
use crate::plan::consts::AGG_CMP_NE;
use core::ffi::c_int;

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

fn as_query(node: Expr<'_>) -> Option<Query<'_>> {
    node.and_then(PgRef::cast)
}

/* Row security */

pub unsafe extern "C" fn agg_query_has_rls(root: *mut HostPlannerInfo) -> bool {
    ile_pg_entry!(true, { query_has_rls_root_impl(crate::pg::planner_node(&root.cast())) })
}
pub fn query_has_rls_root_impl(root: Option<PgRef<'_, sys::PlannerInfo>>) -> Found {
    let query = root.and_then(PgRef::<sys::PlannerInfo>::parse);
    query.map_or(Ok(true), rls::query_is_secured)
}
pub(crate) fn query_reads_rls_impl(node: Option<Query<'_>>) -> Found {
    node.map_or(Ok(false), rls::query_is_secured)
}
pub fn agg_query_reads_rls(node: NodeOpt<'_>) -> bool {
    ile_pg_entry!(true, { query_reads_rls_impl(as_query(crate::pg::tagged(node))) })
}
pub fn rte_has_rls_impl(node: Query<'_>, entry: Option<PgRef<'_, sys::RangeTblEntry>>, invoker_too: bool) -> Found {
    entry.map_or(Ok(true), |entry| rls::is_secured(node, entry, invoker_too))
}
pub fn root_rte_has_rls_impl(
    root: Option<PgRef<'_, sys::PlannerInfo>>,
    entry: Option<PgRef<'_, sys::RangeTblEntry>>,
) -> Found {
    entry.map_or(Ok(true), |entry| rls::root_is_secured(root, entry))
}
pub fn rel_security_ok_impl(planner: Root<'_>, rel: Option<PgRef<'_, sys::RelOptInfo>>) -> Found {
    rel.map_or(Ok(false), |rel| rls::is_open(planner, rel))
}
pub unsafe extern "C" fn agg_rel_security_ok(root: *mut HostPlannerInfo, rel: *mut HostRelOptInfo) -> bool {
    ile_pg_entry!(false, {
        rel_security_ok_impl(crate::pg::required_node(&root.cast())?, crate::pg::planner_node(&rel.cast()))
    })
}
pub(crate) fn relid_has_rls_impl(relid: u32) -> Found {
    rls::relation_has_policies(relid)
}
pub unsafe extern "C" fn agg_relid_has_rls(relid: u32) -> bool {
    ile_pg_entry!(true, { relid_has_rls_impl(relid) })
}

/* Sorts, windows and aggregates */

pub unsafe extern "C" fn agg_sort_raises(clauses: *mut PgList, targets: *mut PgList) -> bool {
    ile_pg_entry!(true, {
        sort_raises(crate::pg::planner_list(&clauses.cast()), crate::pg::planner_list(&targets.cast()))
    })
}
pub unsafe extern "C" fn agg_window_frame_raises(options: c_int, start: Expr<'_>, end: Expr<'_>) -> bool {
    ile_pg_entry!(true, { outputs::frame_raises(options, [start, end]) })
}
pub fn limit_raises_impl(limit: Expr<'_>) -> Found {
    outputs::limit_raises(limit)
}
pub fn query_one_row_impl(node: Query<'_>) -> Found {
    Ok(outputs::gives_one_row(node))
}
pub fn aggref_raises_impl(call: Expr<'_>) -> Found {
    call.and_then(PgRef::cast).map_or(Ok(false), |call| outputs::aggregate_raises(call, false))
}
pub unsafe extern "C" fn agg_aggref_raises(call: *const PgNode) -> bool {
    ile_pg_entry!(true, { aggref_raises_impl(crate::pg::planner_node(&call.cast_mut().cast())) })
}
pub fn agg_aggref_trans_raises(call: Expr<'_>) -> Found {
    call.and_then(PgRef::cast).map_or(Ok(false), |call| outputs::aggregate_raises(call, true))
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
pub fn query_derives_raising_impl(node: Query<'_>) -> Found {
    support::derives_raising(node)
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
    index_col_impl(crate::pg::planner_node(&index.cast_mut().cast()), column)
}

/* What an expression reads */

pub(crate) fn node_has_extern_param_impl(node: Option<PgRef<'_, sys::Node>>) -> Found {
    refs::has_param(node, Some(ParamKind::PARAM_EXTERN), false)
}
pub unsafe extern "C" fn agg_node_has_extern_param(node: Option<PgRef<'_, sys::Node>>) -> bool {
    ile_pg_entry!(false, { node_has_extern_param_impl(node) })
}
pub(crate) fn query_has_extern_param_impl(node: Expr<'_>) -> Found {
    refs::has_param(node, Some(ParamKind::PARAM_EXTERN), true)
}
pub unsafe extern "C" fn agg_query_has_extern_param(node: *const PgNode) -> bool {
    ile_pg_entry!(false, { query_has_extern_param_impl(crate::pg::planner_node(&node.cast_mut().cast())) })
}
pub(crate) fn node_has_exec_param_impl(node: Expr<'_>) -> Found {
    refs::has_param(node, Some(ParamKind::PARAM_EXEC), false)
}
pub unsafe extern "C" fn agg_node_has_exec_param(node: *const PgNode) -> bool {
    ile_pg_entry!(false, { node_has_exec_param_impl(crate::pg::planner_node(&node.cast_mut().cast())) })
}
pub fn has_any_param_impl(node: Expr<'_>) -> Found {
    refs::has_param(node, None, false)
}
pub unsafe extern "C" fn agg_node_has_param(node: *const PgNode) -> bool {
    ile_pg_entry!(false, { has_any_param_impl(crate::pg::planner_node(&node.cast_mut().cast())) })
}
pub(crate) fn node_alone_impl(node: Expr<'_>) -> Found {
    refs::stands_alone(node)
}
pub unsafe extern "C" fn agg_node_alone(node: *mut PgNode) -> bool {
    ile_pg_entry!(false, { node_alone_impl(crate::pg::planner_node(&node.cast())) })
}
pub(crate) fn node_nonstrict_impl(node: Expr<'_>) -> Found {
    refs::is_nonstrict(node)
}
pub(crate) fn node_null_on_null_impl(node: Option<PgRef<'_, sys::Node>>) -> Found {
    refs::is_null_on_null(node)
}
pub unsafe extern "C" fn agg_node_null_on_null(node: Option<PgRef<'_, sys::Node>>) -> bool {
    ile_pg_entry!(false, { node_null_on_null_impl(node) })
}
pub fn outer_refs_node_impl(node: Expr<'_>, depth: c_int) -> Found {
    node.map_or(Ok(false), |node| refs::has_outer_refs(None, depth.max(0) as u32, node))
}
pub(crate) fn query_outer_refs_impl(node: NodeOpt<'_>) -> Found {
    as_query(crate::pg::tagged(node)).map_or(Ok(false), |query| refs::query_has_outer_refs(None, query))
}
pub unsafe fn agg_query_has_outer_refs(node: NodeOpt<'_>) -> bool {
    ile_pg_entry!(false, { query_outer_refs_impl(node) })
}
pub(crate) fn planned_query_has_outer_refs_impl(planner: Root<'_>) -> Found {
    let root = planner;
    root.parse().map_or(Ok(false), |query| refs::query_has_outer_refs(Some(root), query))
}

/* Subplans */

pub fn initplan_ok_impl(planner: Root<'_>, param: Option<PgRef<'_, sys::Param>>) -> Found {
    let Some(param) = param else { return Ok(false) };
    let root = planner;
    raise::init_plan_of(root, param).map_or(Ok(false), |plan| raise::init_plan_is_quiet(root, plan))
}
pub unsafe extern "C" fn initplan_ok(root: *mut HostPlannerInfo, param: Option<PgRef<'_, sys::Param>>) -> bool {
    ile_pg_entry!(false, { initplan_ok_impl(crate::pg::required_node(&root.cast())?, param) })
}
pub(crate) fn subplan_ok_impl(planner: Root<'_>, plan: Option<PgRef<'_, sys::SubPlan>>) -> Found {
    plan.map_or(Ok(false), |plan| raise::hashed_plan_is_quiet(planner, plan))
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

pub(crate) use super::raise::inner_quals as agg_inner_quals;
pub fn rte_raises_itself_impl(entry: Option<PgRef<'_, sys::RangeTblEntry>>) -> Found {
    entry.map_or(Ok(false), raise::entry_raises_itself)
}
pub unsafe extern "C" fn agg_rte_raises_itself(entry: *const PgNode) -> bool {
    ile_pg_entry!(true, { rte_raises_itself_impl(crate::pg::planner_node(&entry.cast_mut().cast())) })
}
pub fn node_raises_itself_impl(node: Option<PgRef<'_, sys::Node>>) -> Found {
    node.map_or(Ok(false), raise::node_raises_itself)
}
pub fn node_may_raise_impl(node: Expr<'_>) -> Found {
    RaiseWalk::default().answer(node)
}
pub unsafe extern "C" fn agg_node_may_raise(node: *mut PgNode) -> bool {
    ile_pg_entry!(true, { node_may_raise_impl(crate::pg::planner_node(&node.cast())) })
}
pub(crate) fn unplanned_node_may_raise_impl(node: Expr<'_>) -> Found {
    let flags = RaiseFlags { unplanned: true, ..RaiseFlags::default() };
    RaiseWalk { flags, ..RaiseWalk::default() }.answer(node)
}
pub unsafe extern "C" fn agg_unplanned_node_may_raise(node: *mut PgNode) -> bool {
    ile_pg_entry!(true, { unplanned_node_may_raise_impl(crate::pg::planner_node(&node.cast())) })
}
pub(crate) fn node_quiet_impl(node: Expr<'_>) -> Found {
    Ok(!planner::is_volatile(node)? && !planner::has_subplans(node)? && !RaiseWalk::default().answer(node)?)
}
pub unsafe extern "C" fn agg_node_quiet(node: *mut PgNode) -> bool {
    ile_pg_entry!(false, { node_quiet_impl(crate::pg::planner_node(&node.cast())) })
}
pub fn rinfos_may_raise_impl(clauses: PgListRef<'_, Node>) -> Found {
    for clause in clauses.of::<sys::RestrictInfo>().filter(|clause| !clause.pseudoconstant()) {
        if RaiseWalk::default().answer(clause.clause())? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn query_qual_may_raise_impl(of: Query<'_>, node: Expr<'_>) -> Found {
    RaiseWalk::of_query(of).answer(node)
}
/// `node` runs for the rows that the WHERE clause of the query keeps.
pub(crate) fn query_expr_may_raise_impl<'a>(query: Query<'a>, node: Expr<'a>) -> Found {
    let quals = raise::query_quals(query)?;
    RaiseWalk { quals, base_queries: 1, ..RaiseWalk::of_query(query) }.answer(node)
}
/// `node` is no longer computed when a plan of ours replaces the query.
pub unsafe fn agg_query_dropped_may_raise(of: NodeOpt<'_>, node: NodeOpt<'_>) -> Found {
    let flags = RaiseFlags { unrun: true, unplanned: true, ..RaiseFlags::default() };
    RaiseWalk {
        flags,
        ..RaiseWalk::of_query(
            as_query(crate::pg::tagged(of)).ok_or_else(|| SiftError::invariant("a check has a query"))?,
        )
    }
    .answer(crate::pg::tagged(node))
}
pub(crate) fn query_aggregates_raise(query: Query<'_>) -> Found {
    let mut raises = |node: PgRef<'_, Node>| {
        node.cast::<sys::Aggref>().map(|call| query_expr_may_raise_impl(query, Some(call.node()))).transpose()
    };
    Ok(finds(query.target_list().node(), false, &mut raises)? || finds(query.having_qual(), false, &mut raises)?)
}

fn cte_walk<'a>(quiet: PgListRef<'a, Node>) -> RaiseWalk<'a> {
    let flags = RaiseFlags { outer_ctes: true, ..RaiseFlags::default() };
    RaiseWalk { flags, quiet_ctes: quiet.iter().flatten().collect(), ..RaiseWalk::default() }
}
pub(crate) fn cte_query_may_raise_impl(node: NodeOpt<'_>) -> Found {
    cte_walk(PgListRef::NIL).answer(crate::pg::tagged(node))
}
pub(crate) fn cte_query_may_raise_except_impl(node: NodeOpt<'_>, quiet: PgListRef<'_, Node>) -> Found {
    cte_walk(quiet).answer(crate::pg::tagged(node))
}
/// `node` is part of the body of a CTE, below the queries `outer`, or that body itself.
pub(crate) fn cte_body_expr_may_raise_stack_impl(
    outer: PgListRef<'_, Node>,
    body: Option<Query<'_>>,
    node: Expr<'_>,
    quiet: PgListRef<'_, Node>,
    use_quals: bool,
) -> Found {
    let is_query = as_query(node).is_some();
    let body = body.filter(|_| !is_query);
    let queries: Vec<_> = outer.of::<sys::Query>().chain(body).collect();
    let quals = body.filter(|_| use_quals).map_or(Ok(None), raise::query_quals)?;
    let base_queries = queries.len() + usize::from(is_query);
    let quiet_ctes = quiet.iter().flatten().collect();
    RaiseWalk { quals, base_queries, queries, quiet_ctes, ..RaiseWalk::default() }.answer(node)
}

/// `node` runs in the planned query for rows for which `quals` holds.
pub fn planned_expr_may_raise_after_impl(planner: Root<'_>, node: Expr<'_>, quals: Expr<'_>) -> Found {
    RaiseWalk { quals: quals, base_queries: 1, ..RaiseWalk::planned(planner) }.answer(node)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_planned_qual_may_raise(root: *mut HostPlannerInfo, node: *mut PgNode) -> bool {
    ile_pg_entry!(true, {
        planned_expr_may_raise_after_impl(
            crate::pg::required_node(&root.cast())?,
            crate::pg::planner_node(&node.cast()),
            None,
        )
    })
}
pub(crate) fn planned_expression_raises(planner: Root<'_>, node: Expr<'_>) -> Found {
    let quals = planner.parse().and_then(|q| q.jointree()).and_then(|tree| tree.quals());
    RaiseWalk { quals, base_queries: 1, ..RaiseWalk::planned(planner) }.answer(node)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_planned_expr_may_raise(root: *mut HostPlannerInfo, node: *mut PgNode) -> bool {
    ile_pg_entry!(true, {
        planned_expression_raises(crate::pg::required_node(&root.cast())?, crate::pg::planner_node(&node.cast()))
    })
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
    ile_pg_entry!(true, {
        planned_clauses_raise(
            crate::pg::required_node(&root.cast())?,
            crate::pg::planner_list(&clauses.cast_mut().cast()),
        )
    })
}
fn virtual_walk<'a>(planner: Option<Root<'a>>) -> RaiseWalk<'a> {
    let walk = planner.map_or_else(RaiseWalk::default, RaiseWalk::planned);
    RaiseWalk { flags: RaiseFlags { virtual_top: true, ..RaiseFlags::default() }, ..walk }
}
/// The columns of `node` are those of a relation that the planner made for the query.
pub(crate) fn planned_virtual_expr_may_raise_after_impl(
    planner: Option<Root<'_>>,
    node: NodeOpt<'_>,
    quals: Expr<'_>,
) -> Found {
    RaiseWalk { quals: quals, base_queries: 1, ..virtual_walk(planner) }.answer(crate::pg::tagged(node))
}
pub(crate) fn planned_virtual_opt_impl(planner: Option<Root<'_>>, node: Expr<'_>, ignore_bc_trunc: bool) -> Found {
    let mut walk = virtual_walk(planner);
    walk.flags.ignore_bc_trunc = ignore_bc_trunc;
    walk.answer(node)
}
pub unsafe extern "C" fn agg_planned_virtual_expr_may_raise_opt(
    root: *mut HostPlannerInfo,
    node: *mut PgNode,
    ignore_bc_trunc: bool,
) -> bool {
    ile_pg_entry!(true, {
        planned_virtual_opt_impl(
            crate::pg::planner_node(&root.cast()),
            crate::pg::planner_node(&node.cast()),
            ignore_bc_trunc,
        )
    })
}
pub(crate) fn planned_dim_may_raise_impl(planner: Root<'_>, node: Expr<'_>) -> Found {
    let flags = RaiseFlags { unrun: true, ..RaiseFlags::default() };
    RaiseWalk { flags, ..RaiseWalk::planned(planner) }.answer(node)
}
pub fn agg_planned_dim_may_raise(root: Root<'_>, node: Expr<'_>) -> bool {
    ile_pg_entry!(true, { planned_dim_may_raise_impl(root, node) })
}
pub fn planned_query_may_raise_impl(planner: Root<'_>) -> Found {
    RaiseWalk::planned_query_raises(planner)
}
pub fn planned_support_call_may_raise_impl(
    planner: Root<'_>,
    function: u32,
    args: PgListRef<'_, Node>,
    result: u32,
    collation: u32,
) -> Found {
    let mut walk = RaiseWalk { inits: None, ..RaiseWalk::planned(planner) };
    walk.support_raises(function, args, result, collation)
}
