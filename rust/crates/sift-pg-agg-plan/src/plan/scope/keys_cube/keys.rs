use crate::plan::abi::scope::{CSiftScopeLeg, CSiftScopeOpsPrefix, ScopePlan};
use crate::plan::pb::backend::query::catalog_oids;
use crate::plan::scope::match_driver::{match_two_paths, open_legs, single_pairs};
use crate::plan::scope::matching::pairs::{cte_query, plain_table};
use crate::plan::scope::matching::{key_clause, plain_rel_rte};
use crate::plan::scope::periods::is_int_type;
use crate::plan::scope::pg::{cat, nodes};
use crate::plan::scope::pg_leaf::{guc_snapshot, p2u, raw};
use crate::plan::scope::plan_path::fact_attno;
use core::ffi::c_int;
use sift_abi::handles::SiftScopeOps;
use sift_abi::{HostIndexOptInfo, HostPlannerInfo, HostRelOptInfo};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::nodes::OperatorKind;
use sift_pg_base::pg::planning::planning;
use sift_pg_base::pg::{exprs, planner};
use sift_pg_sys::Node;
use sift_pg_sys::pg::{
    CmdType, FromExpr, IndexOptInfo, JoinExpr, JoinType, OpExpr, Param, ParamKind, Query, RTEKind, RangeTblEntry,
    RangeTblRef, RelOptInfo, RelOptKind, SubLink, SubLinkType, TargetEntry, Var,
};

type Expr<'a> = PgRef<'a, Node>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct VarRef {
    rti: i32,
    att: i16,
}

fn var_in(eq: &[VarRef], var: VarRef) -> bool {
    eq.contains(&var)
}

fn resolve_join_var<'p>(query: PgRef<'p, Query>, mut node: Option<Expr<'p>>) -> Option<VarRef> {
    let rtable = query.rtable();
    for _ in 0..8 {
        let var = exprs::unrelabeled(node?)?.cast::<Var>()?;
        let (varno, att) = (var.varno() as i32, var.varattno());
        if var.varlevelsup() != 0 || att <= 0 || varno < 1 {
            return None;
        }
        let rte = rtable.get((varno - 1) as usize)?.cast::<RangeTblEntry>()?;
        if rte.rtekind() != RTEKind::RTE_JOIN {
            return Some(VarRef { rti: varno, att });
        }
        if rte.jointype() != JoinType::JOIN_INNER {
            return None;
        }
        node = rte.joinaliasvars().get((att - 1) as usize);
    }
    None
}

fn resolve_outer_var<'p>(outer: PgRef<'p, Query>, node: Option<Expr<'p>>) -> Option<VarRef> {
    let var = exprs::unrelabeled(node?)?.cast::<Var>()?;
    let (varno, att) = (var.varno() as i32, var.varattno());
    if var.varlevelsup() != 1 || att <= 0 || varno < 1 {
        return None;
    }
    let rte = outer.rtable().get((varno - 1) as usize)?.cast::<RangeTblEntry>()?;
    if rte.rtekind() != RTEKind::RTE_JOIN {
        return Some(VarRef { rti: varno, att });
    }
    if rte.jointype() != JoinType::JOIN_INNER {
        return None;
    }
    resolve_join_var(outer, rte.joinaliasvars().get((att - 1) as usize))
}

fn is_int_eq(op: PgRef<'_, OpExpr>) -> Result<bool, SiftError> {
    let args = op.args();
    if args.len() != 2 {
        return Ok(false);
    }
    let lt = exprs::type_of(args.get(0))?;
    let rt = exprs::type_of(args.get(1))?;
    Ok(is_int_type(lt) && is_int_type(rt) && nodes::operator_strategy(u64::from(op.opno()), 1976)? == 3)
}

fn any_sublink_lhs<'p>(sublink: PgRef<'p, SubLink>) -> Result<Option<Expr<'p>>, SiftError> {
    if sublink.sub_link_type() != SubLinkType::ANY_SUBLINK
        || sublink.subselect().and_then(PgRef::cast::<Query>).is_none()
    {
        return Ok(None);
    }
    let Some((OperatorKind::Call, test)) = sublink.testexpr().and_then(PgRef::operator) else {
        return Ok(None);
    };
    if !is_int_eq(test)? {
        return Ok(None);
    }
    let args = test.args();
    let (Some(left), Some(right)) = (args.get(0).and_then(exprs::unrelabeled), args.get(1).and_then(exprs::unrelabeled))
    else {
        return Ok(None);
    };
    let is_sublink_param = |e: Expr<'_>| e.cast::<Param>().is_some_and(|p| p.paramkind() == ParamKind::PARAM_SUBLINK);
    if is_sublink_param(right) {
        return Ok(Some(left));
    }
    if is_sublink_param(left) {
        return Ok(Some(right));
    }
    Ok(None)
}

fn flatten_route_node<'p>(node: Option<Expr<'p>>, rtis: &mut Vec<i32>, quals: &mut Vec<Expr<'p>>) -> bool {
    let Some(node) = node else { return false };
    if let Some(rtref) = node.cast::<RangeTblRef>() {
        rtis.push(rtref.rtindex() as i32);
        return true;
    }
    if let Some(from) = node.cast::<FromExpr>() {
        if let Some(q) = from.quals() {
            quals.extend(exprs::implicit_ands(q));
        }
        return from.fromlist().iter().all(|item| flatten_route_node(item, rtis, quals));
    }
    if let Some(join) = node.cast::<JoinExpr>() {
        match join.jointype() {
            JoinType::JOIN_LEFT | JoinType::JOIN_ANTI => return flatten_route_node(join.larg(), rtis, quals),
            JoinType::JOIN_INNER | JoinType::JOIN_SEMI => {
                if let Some(q) = join.quals() {
                    quals.extend(exprs::implicit_ands(q));
                }
                return flatten_route_node(join.larg(), rtis, quals) && flatten_route_node(join.rarg(), rtis, quals);
            }
            _ => return false,
        }
    }
    false
}

fn query_sub_ok(query: PgRef<'_, Query>, for_exists: bool) -> Result<bool, SiftError> {
    let base_ok = query.command_type() == CmdType::CMD_SELECT
        && !query.has_row_security()
        && nodes::query_reads_rls(query.as_ptr().cast())? == 0
        && query.set_operations().is_none()
        && query.jointree().is_some();
    let agg_ok = !for_exists
        || (!query.has_aggs()
            && query.group_clause().is_empty()
            && query.grouping_sets().is_empty()
            && query.having_qual().is_none());
    Ok(base_ok && agg_ok)
}

fn pred_covers(pred: PgListRef<'_, Node>, quals: &[Expr<'_>], rti: i32) -> Result<bool, SiftError> {
    for item in pred.iter().flatten() {
        let copied = exprs::copied_to_entry(item, rti as u32)?;
        let mut found = false;
        for &q in quals {
            if exprs::equal(Some(q), Some(copied))? {
                found = true;
                break;
            }
        }
        if !found {
            return Ok(false);
        }
    }
    Ok(true)
}

fn route_int_keys(keys: Expr<'_>) -> Result<bool, SiftError> {
    let t = exprs::type_of(Some(keys))?;
    let elem = exprs::element_type(t)?;
    Ok(is_int_type(if elem != 0 { elem } else { t }))
}

fn route_exists_key<'p>(
    outer: PgRef<'p, Query>,
    outer_eq: &[VarRef],
    sub: PgRef<'p, Query>,
    legs: &[CSiftScopeLeg; 2],
    nlegs: i32,
    depth: i32,
) -> Result<Option<Expr<'p>>, SiftError> {
    if depth >= 4 {
        return Ok(None);
    }
    let (mut rtis, mut quals) = (Vec::new(), Vec::new());
    if !flatten_route_node(sub.jointree().map(PgRef::node), &mut rtis, &mut quals) {
        return Ok(None);
    }
    let mut seeds = Vec::new();
    for &q in &quals {
        let Some((OperatorKind::Call, op)) = q.operator() else { continue };
        if !is_int_eq(op)? {
            continue;
        }
        let args = op.args();
        let (a0, a1) = (args.get(0), args.get(1));
        let (ov, iv) = if let Some(o) = resolve_outer_var(outer, a0) {
            (o, resolve_join_var(sub, a1))
        } else if let Some(o) = resolve_outer_var(outer, a1) {
            (o, resolve_join_var(sub, a0))
        } else {
            continue;
        };
        if let Some(iv) = iv
            && rtis.contains(&iv.rti)
            && var_in(outer_eq, ov)
            && !var_in(&seeds, iv)
            && seeds.len() < 8
        {
            seeds.push(iv);
        }
    }
    if seeds.is_empty() {
        return Ok(None);
    }
    route_query_key_vars(sub, &rtis, &quals, &seeds, legs, nlegs, depth)
}

fn route_query_key<'p>(
    query: PgRef<'p, Query>,
    out_att: i16,
    legs: &[CSiftScopeLeg; 2],
    nlegs: i32,
    depth: i32,
) -> Result<Option<Expr<'p>>, SiftError> {
    if depth >= 4 || !query_sub_ok(query, false)? {
        return Ok(None);
    }
    let te_expr = query
        .target_list()
        .of::<TargetEntry>()
        .find(|te| !te.resjunk() && te.resno() == out_att)
        .and_then(PgRef::<TargetEntry>::expr);
    let Some(tv) = resolve_join_var(query, te_expr) else {
        return Ok(None);
    };
    let (mut rtis, mut quals) = (Vec::new(), Vec::new());
    if !flatten_route_node(query.jointree().map(PgRef::node), &mut rtis, &mut quals) || !rtis.contains(&tv.rti) {
        return Ok(None);
    }
    route_query_key_vars(query, &rtis, &quals, &[tv], legs, nlegs, depth)
}

fn route_query_key_vars<'p>(
    query: PgRef<'p, Query>,
    rtis: &[i32],
    quals: &[Expr<'p>],
    seeds: &[VarRef],
    legs: &[CSiftScopeLeg; 2],
    nlegs: i32,
    depth: i32,
) -> Result<Option<Expr<'p>>, SiftError> {
    let mut eq: Vec<VarRef> = seeds.iter().copied().take(32).collect();
    loop {
        let mut changed = false;
        for &q in quals {
            let Some((OperatorKind::Call, op)) = q.operator() else { continue };
            if !is_int_eq(op)? {
                continue;
            }
            let args = op.args();
            let (Some(lv), Some(rv)) = (resolve_join_var(query, args.get(0)), resolve_join_var(query, args.get(1)))
            else {
                continue;
            };
            if !rtis.contains(&lv.rti) || !rtis.contains(&rv.rti) {
                continue;
            }
            if var_in(&eq, lv) && !var_in(&eq, rv) && eq.len() < 32 {
                eq.push(rv);
                changed = true;
            } else if var_in(&eq, rv) && !var_in(&eq, lv) && eq.len() < 32 {
                eq.push(lv);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    if nlegs == 1 {
        let leg0 = &legs[0];
        // SAFETY: the index predicate list is live for the planning of this query.
        let pred = unsafe { PgListRef::from_raw(leg0.pred.cast()) };
        for &v in &eq {
            if v.att != leg0.member
                || !plain_rel_rte(query.as_ptr().cast(), v.rti, leg0.rel)?
                || !pred_covers(pred, quals, v.rti)?
            {
                continue;
            }
            for &q in quals {
                let mut k = 0u64;
                if key_clause(p2u(q.as_ptr()), v.rti, leg0.key, &mut k)? {
                    // SAFETY: `key_clause` returns a sub-node of `q`.
                    let Some(keys) = (unsafe { PgRef::<Node>::from_raw(crate::pg::u64_ptr(k)) }) else { continue };
                    if !planner::reads_level(Some(keys), 0)?
                        && !planner::is_volatile(Some(keys))?
                        && !planner::has_subplans(Some(keys))?
                        && route_int_keys(keys)?
                    {
                        return Ok(Some(keys));
                    }
                }
            }
        }
    }
    for &q in quals {
        let Some(sublink) = q.cast::<SubLink>() else { continue };
        let Some(sub) = sublink.subselect().and_then(PgRef::cast::<Query>) else { continue };
        if sublink.sub_link_type() == SubLinkType::EXISTS_SUBLINK {
            if !query_sub_ok(sub, true)? {
                continue;
            }
            if let Some(k) = route_exists_key(query, &eq, sub, legs, nlegs, depth + 1)? {
                return Ok(Some(k));
            }
            continue;
        }
        let Some(lhs) = any_sublink_lhs(sublink)? else { continue };
        let Some(v) = resolve_join_var(query, Some(lhs)) else { continue };
        if !var_in(&eq, v) {
            continue;
        }
        if planner::reads_level(Some(sub.node()), 1)?
            || sub.has_row_security()
            || nodes::query_reads_rls(sub.as_ptr().cast())? != 0
        {
            continue;
        }
        if nlegs == 1 {
            if let Some(k) = route_query_key(sub, 1, legs, nlegs, depth + 1)? {
                return Ok(Some(k));
            }
        } else if nlegs == 2 {
            let matched = match_two_paths(sub.as_ptr().cast(), legs, true)?;
            // SAFETY: `match_two_paths` returns a live `Query` in the planner context.
            if let Some(matched) = matched.ok().and_then(|q| unsafe { PgRef::<Query>::from_raw(q.cast()) })
                && let Some(k) = route_query_key(matched, 1, legs, 1, depth + 1)?
            {
                return Ok(Some(k));
            }
        }
    }
    Ok(None)
}

pub fn route_match_query<'p>(
    p: &mut ScopePlan<'p>,
    ord: i32,
    fact_att: i16,
    pairs_att: i16,
) -> Result<Option<PgRef<'p, Node>>, SiftError> {
    if !p.route {
        return Ok(None);
    }
    let (Some(pairs), Some(pairs_raw)) = (p.pairs, p.pairs_raw) else {
        return Ok(None);
    };
    let (legs, nlegs) = open_legs(p, ord)?;
    let Some(rte) = p.root.rte(pairs.relid()) else {
        return Ok(None);
    };
    if nlegs <= 0
        || !(rte.rtekind() == RTEKind::RTE_SUBQUERY || !cte_query(p.root.as_ptr().cast(), rte.as_ptr().cast())?.is_null())
        || !single_pairs(p, ord)?
        || !p.read_layout(ord)?
        || fact_attno(p, p.layout.member_col)? != fact_att
    {
        return Ok(None);
    }
    let kt = cat::tail::attribute_type(u64::from(legs[0].rel), legs[0].key as u64)?[0] as u32;
    if !is_int_type(kt) || !p.finds_key(kt, kt)? {
        return Ok(None);
    }
    route_query_key(pairs_raw, pairs_att, &legs, nlegs, 0)
}

pub fn route_member_matches(
    pl: &mut ScopePlan<'_>,
    dim: Option<PgRef<'_, RelOptInfo>>,
    fact_att: i16,
) -> Result<Option<c_int>, SiftError> {
    pl.open()?;
    let n = pl.scopes()?;
    let mut found = None;
    for o in 0..n {
        if !pl.read_layout(o)? || fact_attno(pl, pl.layout.member_col)? != fact_att || !single_pairs(pl, o)? {
            continue;
        }
        let (legs, nlegs) = open_legs(pl, o)?;
        let mut has_dim = false;
        if nlegs > 0
            && let Some(dim) = dim
            && legs[0].rel != 0
        {
            for r in dim.relids().iter() {
                if let Some(rte) = pl.root.rte(r as u32)
                    && rte.rtekind() == RTEKind::RTE_RELATION
                    && rte.relid() == legs[0].rel
                {
                    has_dim = true;
                }
            }
        }
        if !has_dim {
            found = Some(o);
            break;
        }
    }
    pl.close()?;
    Ok(found)
}

/// Tries the scopes of `index`, or of the table, and then, with `summaries`, those of the summary indexes. Gives
/// what `routed` finds first and the summary that holds it.
pub fn route_find<'p, T>(
    plan: &mut ScopePlan<'p>,
    fact_att: i16,
    summaries: bool,
    mut routed: impl FnMut(&mut ScopePlan<'p>) -> Result<Option<T>, SiftError>,
) -> Result<Option<(T, u32)>, SiftError> {
    let index = plan.index;
    if let Some(index) = index
        && plan.index_usable(index)?
        && let Some(found) = routed(plan)?
    {
        return Ok(Some((found, 0)));
    }
    let candidates = summaries.then(|| plan.fact.indexlist().of::<IndexOptInfo>()).into_iter().flatten();
    for summary in candidates {
        if holds_fact_column(summary, fact_att)
            && plan.take_index(plan.fact, summary)?
            && raw::<_, IndexOptInfo>(plan.index) == raw(index)
            && let Some(found) = routed(plan)?
        {
            return Ok(Some((found, summary.indexoid())));
        }
    }
    Ok(None)
}

/// Whether the summary index reads `fact_att` first, or does not name what it reads.
fn holds_fact_column(summary: PgRef<'_, IndexOptInfo>, fact_att: i16) -> bool {
    let first = summary.key_columns().iter().next().filter(|_| summary.nkeycolumns() > 0);
    u64::from(summary.relam()) == catalog_oids().scope_am && first.is_none_or(|att| att == 0 || att == fact_att.into())
}

/// The first `cap` scopes, each with its summary index or 0, that list the rows of the fact table of `plan` by
/// `fact_att`.
pub fn route_members(
    plan: &ScopePlan<'_>,
    dim: Option<PgRef<'_, RelOptInfo>>,
    fact_att: i16,
    cap: usize,
) -> Result<Vec<(c_int, u32)>, SiftError> {
    let table = (guc_snapshot()?.0 & 1) != 0
        && plan.fact.reloptkind() == RelOptKind::RELOPT_BASEREL
        && plan.root.rte(plan.fact.relid()).map_or(Ok(false), |rte| plain_table(rte.as_ptr().cast()))?;
    if !table {
        return Ok(Vec::new());
    }
    if let Some(dim) = dim
        && dim.reloptkind() == RelOptKind::RELOPT_BASEREL
        && dim.baserestrictinfo().is_empty()
        && plan.root.rte(dim.relid()).is_some_and(|rte| rte.rtekind() == RTEKind::RTE_RELATION)
    {
        return Ok(Vec::new());
    }
    let mut routes = Vec::new();
    let mut fresh = *plan;
    fresh.route = true;
    if let Some(index) = plan.index {
        let mut own = fresh;
        if own.index_usable(index)?
            && let Some(ord) = route_member_matches(&mut own, dim, fact_att)?
        {
            routes.push((ord, 0));
        }
    }
    for summary in plan.fact.indexlist().of::<IndexOptInfo>() {
        if routes.len() >= cap {
            break;
        }
        let mut candidate = fresh;
        if holds_fact_column(summary, fact_att)
            && candidate.take_index(plan.fact, summary)?
            && raw::<_, IndexOptInfo>(candidate.index) == raw(plan.index)
            && let Some(ord) = route_member_matches(&mut candidate, dim, fact_att)?
        {
            routes.push((ord, summary.indexoid()));
        }
    }
    Ok(routes)
}

/// The first scope, with its summary index or 0, that lists the rows of `fact` by `fact_att`.
///
/// # Safety
/// Call in a hook of the planner for `root`, with its relations and an index of `fact`, or null for the table.
pub unsafe fn scope_route_member(
    scope: *const SiftScopeOps,
    root: *mut HostPlannerInfo,
    [fact, dim]: [*mut HostRelOptInfo; 2],
    index: *mut HostIndexOptInfo,
    fact_att: i16,
) -> Result<Option<(c_int, u32)>, SiftError> {
    // SAFETY: as the caller answers; the operations of a store are static.
    unsafe {
        let ops = &*scope.cast::<CSiftScopeOpsPrefix>();
        planning(root.cast(), |query| {
            let Some(fact) = query.given(fact.cast()) else {
                return Ok(None);
            };
            let mut plan = ScopePlan::new(ops, query.root(), fact);
            plan.index = query.given(index.cast());
            Ok(route_members(&plan, query.given(dim.cast()), fact_att, 1)?.first().copied())
        })
    }
}
