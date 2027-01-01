#![cfg(feature = "host-pg")]
use super::leaf::JoinOriginsRs;
use crate::ile::safety::rte_raises_itself_impl;
use crate::pg::{opt_abi, planner_node, required_node};
use crate::plan::bridge::pg_ast::check_stack_and_int;
use crate::plan::fields::{child, list_node, required, typed};
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt, PgSet};
use sift_pg_sys::pg as sys;
pub(crate) struct JoinPlans<'p>(pub &'p JoinOriginsRs<'p>);
type Node<'p> = Option<PgRef<'p, PgNode>>;

use crate::plan::cte::join_pin::scan_origin_id_rs;
use crate::plan::cte::leaf::{
    NK_ALTSUBPLAN, NK_COALESCE, NK_CONST, NK_RELABEL, NK_SUBPLAN, NK_VAR, PG_AGG_PLAIN, PG_AGG_SORTED, PG_BTREE_AM_OID,
    PG_HEAP_AM_OID, PG_JOIN_ANTI, PG_JOIN_FULL, PG_JOIN_INNER, PG_JOIN_LEFT, PG_JOIN_RIGHT, PG_JOIN_SEMI, PG_SL_ANY,
    PG_SL_CTE, PL_FIRST_NORMAL_OID, arr_get, node_tags,
};
use crate::plan::cte::tree::{WalkCtrl, walk_expr};
use crate::plan::host::client::read;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::{client, pg};
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_plan_ir::cte::join_order_driver::{CteJoinOrderHost, JoOriginInfo, JoPlanInfo, JoStmtInfo};
use std::collections::BTreeSet;
fn jo_jtype(jt: u64) -> u8 {
    match jt {
        PG_JOIN_INNER => 0,
        PG_JOIN_LEFT => 1,
        PG_JOIN_FULL => 2,
        PG_JOIN_RIGHT => 3,
        PG_JOIN_SEMI => 4,
        PG_JOIN_ANTI => 5,
        _ => 6,
    }
}
fn quiet_plan_rs(p: Node<'_>) -> Result<bool, SiftError> {
    let Some(p) = p else { return Ok(false) };
    let plan = required::<sys::Plan>(Some(p))?;
    Ok(checks::node_quiet(list_node(plan.qual()))? != 0 && checks::node_quiet(list_node(plan.targetlist()))? != 0)
}
fn quiet_sort_rs(plan: Node<'_>) -> Result<bool, SiftError> {
    let Some(plan) = plan else { return Ok(false) };
    let Some(node) = crate::pg::tagged(Some(plan)) else { return Ok(false) };
    let sort = if let Some(inc) = node.cast::<sys::IncrementalSort>() {
        inc.sort()
    } else {
        node.cast::<sys::Sort>().ok_or_else(|| SiftError::invariant("expected sort plan"))?
    };
    let ncols = sort.num_cols() as usize;
    let ops = sort.sort_operators().cast();
    let idxs = sort.sort_col_idx().cast();
    let tlist = sort.plan().targetlist().as_ptr().cast();
    for i in 0..ncols {
        let op = arr_get(ops, 4, i as u64, false) as u32;
        if op >= PL_FIRST_NORMAL_OID {
            return Ok(false);
        }
        let col = arr_get(idxs, 2, i as u64, true) as i16;
        let te = pg::ast_tle_by_resno(tlist, i64::from(col));
        let ty = pg::expression_info(read::tle_expr(planner_node(&te)).cast())?.ty;
        if checks::user_compared(ty)? != 0 {
            return Ok(false);
        }
    }
    quiet_plan_rs(Some(plan))
}
fn expr_nonnull_rs(n: Node<'_>, input: Node<'_>) -> Result<bool, SiftError> {
    let Some(node) = n else { return Ok(false) };
    let n = node.as_ptr();
    pg::ast_check_stack()?;
    let (_, k, _) = node_tags(n);
    if k == NK_CONST {
        return Ok(read::const_isnull(planner_node(&n)) == 0);
    }
    if k == NK_RELABEL {
        return expr_nonnull_rs(child!(Some(node), RelabelType, arg), input);
    }
    if k == NK_COALESCE {
        for arg in super::leaf::node_list(child!(Some(node), CoalesceExpr, args)).iter() {
            if expr_nonnull_rs(arg, input)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    if k == NK_VAR
        && let Some(ip) = input
    {
        let input_p = ip.as_ptr();
        let att = read::var_attno(n) as i16;
        let plan = required::<sys::Plan>(input)?;
        if att > 0
            && let Some(te) =
                crate::plan::host::cte::expressions::target_by_resno(list_node(plan.targetlist()), att as u64)?
        {
            let input = match node_tags(input_p).2 {
                5 if quiet_sort_rs(input)? => opt_abi(plan.lefttree()),
                7 if plan.qual().is_empty() && quiet_plan_rs(input)? => child!(input, SubqueryScan, subplan),
                _ => None,
            };
            let expr = child!(Some(te), TargetEntry, expr);
            return expr_nonnull_rs(expr, input);
        }
    }
    Ok(false)
}
fn collect_subplans_rs(expr: Node<'_>, ids: &mut BTreeSet<i32>) -> Result<(), SiftError> {
    let Some(expr) = expr else { return Ok(()) };
    walk_expr(expr.as_ptr(), true, &mut |n| {
        let (_, k, _) = node_tags(n);
        if k == NK_SUBPLAN {
            ids.insert(required_node::<sys::SubPlan>(&n)?.plan_id());
            return Ok(WalkCtrl::Skip);
        }
        if k == NK_ALTSUBPLAN {
            for sp in required_node::<sys::AlternativeSubPlan>(&n)?.subplans().of::<sys::SubPlan>() {
                ids.insert(sp.plan_id());
            }
            return Ok(WalkCtrl::Skip);
        }
        Ok(WalkCtrl::Recurse)
    })?;
    Ok(())
}
impl<'p> CteJoinOrderHost for JoinPlans<'p> {
    type Node = PgRef<'p, PgNode>;
    type List = PgListRef<'p, PgNode>;
    type Set = PgSet<'p>;
    type RTable = PgListRef<'p, sys::Node>;
    type Error = SiftError;
    fn check_stack_and_int(&mut self) -> Result<(), Self::Error> {
        check_stack_and_int()
    }
    fn subplan_at(&self, list: Self::List, index: usize) -> Option<Node<'p>> {
        (index < list.len()).then(|| list.get(index))
    }
    fn stmt_info(&self, stmt: Node<'p>) -> JoStmtInfo<Node<'p>, Self::List, Self::RTable> {
        let Some(stmt) = typed::<sys::PlannedStmt>(stmt) else { return JoStmtInfo::default() };
        JoStmtInfo {
            plan_tree: opt_abi(stmt.plan_tree()),
            rtable: stmt.rtable(),
            subplans: super::leaf::node_list(list_node(stmt.subplans())),
        }
    }
    fn plan_info(&self, plan: Node<'p>) -> JoPlanInfo<Node<'p>, Self::List, Self::Set> {
        let mut out = JoPlanInfo::default();
        let Some(plan) = plan else { return out };
        let Some(base) = typed::<sys::Plan>(Some(plan)) else { return out };
        let p = plan.as_ptr();
        let (raw_tag, _, pk, _, _) = client::node_tags(p, false);
        out.raw_tag = raw_tag as i32;
        out.kind = if pk <= 27 { pk } else { 0 };
        out.jointype = 6;
        out.lefttree = opt_abi(base.lefttree());
        out.righttree = opt_abi(base.righttree());
        out.init_plan = super::leaf::node_list(list_node(base.init_plan()));
        let mut fl = u32::from(base.parallel_aware())
            | (u32::from(base.async_capable()) << 1)
            | (u32::from(!out.init_plan.is_empty()) << 2)
            | (u32::from(!base.ext_param().is_empty()) << 3)
            | (u32::from(!base.qual().is_empty()) << 4);
        let mut all_cte_or_any = true;
        let mut all_cte = true;
        for sp in out.init_plan.iter().flatten() {
            let Some(subplan) = typed::<sys::SubPlan>(Some(sp)) else { return out };
            let slt = subplan.sub_link_type().0 as u64;
            if slt != PG_SL_CTE {
                all_cte = false;
                if !(slt == PG_SL_ANY && subplan.args().is_empty() && subplan.par_param().is_empty()) {
                    all_cte_or_any = false;
                }
            }
        }
        if all_cte_or_any {
            fl |= 1 << 9;
        }
        if all_cte {
            fl |= 1 << 10;
        }
        if let Some(scan) = base.cast::<sys::Scan>() {
            out.scanrelid = scan.scanrelid();
        }
        match pk {
            1..=3 => out.jointype = jo_jtype(planner_node::<sys::Join>(&p).map_or(0, |v| v.jointype().0 as u64)),
            7 => {
                out.subplan = child!(Some(plan), SubqueryScan, subplan);
            }
            8 => {
                if planner_node::<sys::Result>(&p).is_some_and(|v| v.resconstantqual().is_some()) {
                    fl |= 1 << 6;
                }
            }
            9 => {
                out.cte_plan_id = planner_node::<sys::CteScan>(&p).map_or(0, |v| v.cte_plan_id() as i32);
            }
            10 => {
                let Some(node) = planner_node::<sys::Agg>(&p) else { return out };
                if node.aggstrategy().0 as u64 == PG_AGG_PLAIN && node.grouping_sets().is_empty() {
                    fl |= 1 << 5;
                }
            }
            11 if crate::plan::fields::window_has_offsets(base) => fl |= 1 << 7,
            18 | 19 => {
                let (id, filtered) = if pk == 18 {
                    let Some(node) = planner_node::<sys::IndexScan>(&p) else { return out };
                    (node.indexid() as u64, !node.indexqual().is_empty() || !node.indexorderby().is_empty())
                } else {
                    let Some(node) = planner_node::<sys::IndexOnlyScan>(&p) else { return out };
                    (node.indexid() as u64, !node.indexqual().is_empty() || !node.indexorderby().is_empty())
                };

                out.index_oid = id as u32;
                if filtered {
                    fl |= 1 << 8;
                }
            }
            20 => {
                let Some(scan) = base.cast::<sys::CustomScan>() else { return out };
                out.children = super::leaf::node_list(list_node(scan.custom_plans()));
                out.custom_relids = scan.custom_relids();
            }
            21 => out.children = super::leaf::node_list(child!(Some(plan), Append, appendplans)),
            22 => out.children = super::leaf::node_list(child!(Some(plan), MergeAppend, mergeplans)),
            23 | 24 => out.children = super::leaf::node_list(crate::plan::fields::bitmap_plans(base)),
            _ => {}
        }
        out.flags = fl;
        out
    }
    fn agg_sorted_drains_ok(&mut self, plan: Node<'p>) -> Result<bool, SiftError> {
        let Some(plan) = plan else { return Ok(false) };
        let p = plan.as_ptr();
        let pg_plan = required::<sys::Plan>(Some(plan))?;
        let targets = list_node(pg_plan.targetlist());
        let tlist = pg_plan.targetlist().as_ptr().cast();
        let node = required_node::<sys::Agg>(&p)?;
        let ok = node.aggstrategy().0 as u64 == PG_AGG_SORTED
            && node.grouping_sets().is_empty()
            && checks::node_quiet(list_node(pg_plan.qual()))? != 0
            && pg::ast_volatile(tlist)? == 0
            && pg::ast_subplans(tlist)? == 0;
        if !ok {
            return Ok(false);
        }
        for te in super::leaf::node_list(targets).iter() {
            let ex = child!(te, TargetEntry, expr);
            if pg::ast_agg(ex.as_ptr())? == 0 && checks::node_quiet(ex)? == 0 {
                return Ok(false);
            }
        }
        Ok(true)
    }
    fn join_extra_quiet(&mut self, join: Node<'p>, hash_inner: Node<'p>) -> Result<bool, SiftError> {
        let Some(join) = join else { return Ok(false) };
        if let Some(hash_inner) = hash_inner {
            let node = required::<sys::HashJoin>(Some(join))?;
            let hash = required::<sys::Hash>(Some(hash_inner))?;
            Ok(checks::node_quiet(list_node(hash.hashkeys()))? != 0
                && checks::node_quiet(list_node(node.hashclauses()))? != 0
                && checks::node_quiet(list_node(node.hashkeys()))? != 0)
        } else {
            let node = required::<sys::Join>(Some(join))?;
            Ok(checks::node_quiet(list_node(node.joinqual()))? != 0
                && (node_tags(join.as_ptr()).2 != 2
                    || checks::node_quiet(list_node(required::<sys::MergeJoin>(Some(join))?.mergeclauses()))? != 0))
        }
    }
    fn merge_outer_keys_nonnull(&mut self, merge: Node<'p>, outer: Node<'p>) -> Result<bool, SiftError> {
        let Some(merge) = merge else { return Ok(false) };
        for cl in required::<sys::MergeJoin>(Some(merge))?.mergeclauses().of::<sys::OpExpr>() {
            if !expr_nonnull_rs(opt_abi(cl.args().get(0)), outer)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
    fn root_outer_exprs_ok(&mut self, plan: Node<'p>, check_joinqual: bool) -> Result<bool, SiftError> {
        let Some(plan) = plan else { return Ok(false) };
        let p = plan.as_ptr();
        let plan_ref = required_node::<sys::Plan>(&p)?;
        let q = plan_ref.qual().as_ptr().cast::<PgNode>();
        let tl = plan_ref.targetlist().as_ptr().cast::<PgNode>();
        let mut ok = pg::ast_volatile(q)? == 0
            && pg::ast_subplans(q)? == 0
            && pg::ast_volatile(tl)? == 0
            && pg::ast_subplans(tl)? == 0;
        if ok && check_joinqual {
            let jq = required_node::<sys::Join>(&p)?.joinqual().as_ptr().cast();
            ok = pg::ast_volatile(jq)? == 0 && pg::ast_subplans(jq)? == 0;
        }
        Ok(ok)
    }
    fn plan_subplan_ids(&mut self, plan: Node<'p>, include_initplan: bool) -> Result<Vec<i32>, SiftError> {
        let Some(plan) = plan else { return Ok(Vec::new()) };
        let p = plan.as_ptr();
        let mut ids = BTreeSet::new();
        let extra = match node_tags(p).2 {
            20 => child!(Some(plan), CustomScan, custom_exprs),
            1..=3 => child!(Some(plan), Join, joinqual),
            _ => None,
        };
        let pg_plan = required::<sys::Plan>(Some(plan))?;
        for expr in [list_node(pg_plan.qual()), list_node(pg_plan.targetlist()), extra] {
            collect_subplans_rs(expr, &mut ids)?;
        }
        if include_initplan {
            for sp in pg_plan.init_plan().of::<sys::SubPlan>() {
                ids.insert(sp.plan_id());
            }
        }
        Ok(ids.into_iter().collect())
    }
    fn lookup_rel_ok(&mut self, rtable: Self::RTable, rti: u32, index_oid: u32) -> Result<bool, SiftError> {
        let Some(rte) = rti.checked_sub(1).and_then(|index| rtable.get(index as usize)?.cast::<sys::RangeTblEntry>())
        else {
            return Ok(false);
        };
        let relid = u64::from(rte.relid());
        let relam = pg::relation_am(relid)?;
        if relam != PG_HEAP_AM_OID || rte_raises_itself_impl(Some(rte))? {
            return Ok(false);
        }
        if index_oid != 0 {
            let iam = pg::relation_am(u64::from(index_oid))?;
            if iam != PG_BTREE_AM_OID {
                return Ok(false);
            }
        }
        Ok(true)
    }
    fn scan_origin_id(&self, rtable: Self::RTable, rti: u32) -> i32 {
        scan_origin_id_rs(rti.checked_sub(1).and_then(|index| rtable.get(index as usize)?.cast::<sys::RangeTblEntry>()))
    }
    fn origin_info(&self, scan_id: i32) -> JoOriginInfo<Node<'p>> {
        let o = self.0;
        let Some(so) = o.scans.get(scan_id as usize) else {
            return JoOriginInfo::default();
        };
        JoOriginInfo {
            valid: true,
            has_cte: !so.cte.is_none(),
            cte_id: so.cte_id,
            rte: so.rte,
            in_raising: o.raising_ctes.contains(&so.cte_id),
            in_nonempty_quiet: o.nonempty_quiet_ctes.contains(&so.cte_id),
            in_quiet_lookups: o.quiet_lookups.contains(&scan_id),
        }
    }
    fn initplan_ids(&self, init_plan: Self::List) -> Vec<i32> {
        init_plan
            .iter()
            .flatten()
            .map(|sp| planner_node::<sys::SubPlan>(&sp.as_ptr()).map_or(0, |v| v.plan_id() as i32))
            .collect()
    }
    fn quiet_plan(&mut self, plan: Node<'p>) -> Result<bool, SiftError> {
        quiet_plan_rs(plan)
    }
    fn quiet_sort(&mut self, plan: Node<'p>) -> Result<bool, SiftError> {
        quiet_sort_rs(plan)
    }
    fn rte_raises_itself(&mut self, rte: Node<'p>) -> Result<bool, SiftError> {
        let Some(rte) = rte else { return Ok(false) };
        rte_raises_itself_impl(planner_node(&rte.as_ptr().cast()))
    }
    fn subplan_is_quiet(&mut self, stmt: Node<'p>, subplan: Node<'p>) -> Result<bool, SiftError> {
        Ok(checks::quiet_subplan(stmt, subplan)? != 0)
    }
}
