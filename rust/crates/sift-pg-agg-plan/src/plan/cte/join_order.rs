#![cfg(feature = "host-pg")]
use super::leaf::JoinOriginsRs;
use crate::ile::safety::rte_raises_itself_impl;
use crate::plan::bridge::pg_ast::check_stack_and_int;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgSet};
pub(crate) struct JoinPlans<'p>(pub &'p JoinOriginsRs<'p>);
type Node<'p> = Option<PgRef<'p, PgNode>>;

use crate::plan::cte::join_pin::scan_origin_id_rs;
use crate::plan::cte::leaf::{
    FD_ALTSP_PLANS, FD_APP_PLANS, FD_BAND_PLANS, FD_BOR_PLANS, FD_COALESCE_ARGS, FD_CSCAN_EXPRS, FD_CSCAN_PLANS,
    FD_CSCAN_RELIDS, FD_CTESCAN_ID, FD_HASH_KEYS, FD_HJ_CLAUSES, FD_HJ_KEYS, FD_IDX_ID, FD_IDX_ORDERBY, FD_IDX_QUAL,
    FD_IDXONLY_ID, FD_IDXONLY_ORDERBY, FD_IDXONLY_QUAL, FD_ISORT_SORT, FD_MAPP_PLANS, FD_MJ_CLAUSES, FD_PAGG_GSETS,
    FD_PAGG_STRAT, FD_PJOIN_QUAL, FD_PJOIN_TYPE, FD_PLAN_ASYNC, FD_PLAN_EXTPARAM, FD_PLAN_INIT, FD_PLAN_LEFT,
    FD_PLAN_PAR_AWARE, FD_PLAN_QUAL, FD_PLAN_RIGHT, FD_PLAN_TLIST, FD_PSTMT_RTABLE, FD_PSTMT_SUBPLANS, FD_PSTMT_TREE,
    FD_RELABEL_ARG, FD_RES_CONSTQUAL, FD_SCAN_RELID, FD_SORT_COLIDX, FD_SORT_NCOLS, FD_SORT_OPS, FD_SP_ARGS,
    FD_SP_PARPARAM, FD_SP_PLAN_ID, FD_SP_SL_TYPE, FD_SUBQ_SUBPLAN, FD_WIN_END, FD_WIN_START, NK_ALTSUBPLAN,
    NK_COALESCE, NK_CONST, NK_RELABEL, NK_SUBPLAN, NK_VAR, PG_AGG_PLAIN, PG_AGG_SORTED, PG_BTREE_AM_OID,
    PG_HEAP_AM_OID, PG_JOIN_ANTI, PG_JOIN_FULL, PG_JOIN_INNER, PG_JOIN_LEFT, PG_JOIN_RIGHT, PG_JOIN_SEMI, PG_SL_ANY,
    PG_SL_CTE, PL_FIRST_NORMAL_OID, arr_get, fd_addr, fd_get, fd_ptr, node_tags, p_list_nth, p_list_slice,
};
use crate::plan::cte::tree::{WalkCtrl, walk_expr};
use crate::plan::host::client::read;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::{client, pg};
use core::ptr;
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
    Ok(checks::node_quiet(super::leaf::child(Some(p), FD_PLAN_QUAL))? != 0
        && checks::node_quiet(super::leaf::child(Some(p), FD_PLAN_TLIST))? != 0)
}
fn quiet_sort_rs(plan: Node<'_>) -> Result<bool, SiftError> {
    let Some(plan) = plan else { return Ok(false) };
    let plan = plan.as_ptr();
    let (_, _, pk) = node_tags(plan);
    let sort = if pk == 6 { fd_addr(plan, FD_ISORT_SORT) } else { plan };
    let ncols = fd_get(sort, FD_SORT_NCOLS) as usize;
    let ops = fd_ptr(sort, FD_SORT_OPS);
    let idxs = fd_ptr(sort, FD_SORT_COLIDX);
    let tlist = fd_ptr(sort, FD_PLAN_TLIST).cast::<PgNode>();
    for i in 0..ncols {
        let op = arr_get(ops, 4, i as u64, false) as u32;
        if op >= PL_FIRST_NORMAL_OID {
            return Ok(false);
        }
        let col = arr_get(idxs, 2, i as u64, true) as i16;
        let te = pg::ast_tle_by_resno(tlist, i64::from(col));
        let ty = pg::expression_info(read::tle_expr(crate::pg::planner_node(&te)).cast())?.ty;
        if checks::user_compared(ty)? != 0 {
            return Ok(false);
        }
    }
    quiet_plan_rs(unsafe { PgRef::from_raw(sort) })
}
fn expr_nonnull_rs(n: Node<'_>, input: Node<'_>) -> Result<bool, SiftError> {
    let Some(node) = n else { return Ok(false) };
    let n = node.as_ptr();
    pg::ast_check_stack()?;
    let (_, k, _) = node_tags(n);
    if k == NK_CONST {
        return Ok(read::const_isnull(crate::pg::planner_node(&n)) == 0);
    }
    if k == NK_RELABEL {
        return expr_nonnull_rs(super::leaf::child(Some(node), FD_RELABEL_ARG), input);
    }
    if k == NK_COALESCE {
        for arg in super::leaf::node_list(super::leaf::child(Some(node), FD_COALESCE_ARGS)).iter() {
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
        let te = if att > 0 {
            pg::ast_tle_by_resno(fd_ptr(input_p, FD_PLAN_TLIST), i64::from(att))
        } else {
            ptr::null_mut()
        };
        if !te.is_null() {
            let (_, _, ipk) = node_tags(input_p);
            let child = if ipk == 5 && quiet_sort_rs(input)? {
                fd_ptr(input_p, FD_PLAN_LEFT)
            } else if ipk == 7 && fd_get(input_p, FD_PLAN_QUAL) == 0 && quiet_plan_rs(input)? {
                fd_ptr(input_p, FD_SUBQ_SUBPLAN)
            } else {
                ptr::null_mut()
            };
            let (expr, input) =
                unsafe { (PgRef::from_raw(read::tle_expr(crate::pg::planner_node(&te))), PgRef::from_raw(child)) };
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
            ids.insert(fd_get(n, FD_SP_PLAN_ID) as i32);
            return Ok(WalkCtrl::Skip);
        }
        if k == NK_ALTSUBPLAN {
            for &sp in p_list_slice(fd_ptr(n, FD_ALTSP_PLANS)) {
                ids.insert(fd_get(sp, FD_SP_PLAN_ID) as i32);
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
    type RTable = PgListRef<'p, sift_pg_sys::pg::RangeTblEntry>;
    type Error = SiftError;
    fn check_stack_and_int(&mut self) -> Result<(), Self::Error> {
        check_stack_and_int()
    }
    fn subplan_at(&self, list: Self::List, index: usize) -> Option<Node<'p>> {
        (index < list.len()).then(|| list.get(index))
    }
    fn stmt_info(&self, stmt: Node<'p>) -> JoStmtInfo<Node<'p>, Self::List, Self::RTable> {
        let Some(stmt) = stmt else { return JoStmtInfo::default() };
        let p = stmt.as_ptr();
        unsafe {
            JoStmtInfo {
                plan_tree: PgRef::from_raw(fd_ptr(p, FD_PSTMT_TREE)),
                rtable: PgListRef::from_raw(fd_ptr(p, FD_PSTMT_RTABLE).cast()),
                subplans: PgListRef::from_raw(fd_ptr(p, FD_PSTMT_SUBPLANS).cast()),
            }
        }
    }
    fn plan_info(&self, plan: Node<'p>) -> JoPlanInfo<Node<'p>, Self::List, Self::Set> {
        let mut out = JoPlanInfo::default();
        let Some(plan) = plan else { return out };
        let p = plan.as_ptr();
        let child = |field| super::leaf::child(Some(plan), field);
        let list = |field| super::leaf::node_list(child(field));
        let (raw_tag, _, pk, _, _) = client::node_tags(p, false);
        out.raw_tag = raw_tag as i32;
        out.kind = if pk <= 27 { pk } else { 0 };
        out.jointype = 6;
        out.lefttree = child(FD_PLAN_LEFT);
        out.righttree = child(FD_PLAN_RIGHT);
        out.init_plan = list(FD_PLAN_INIT);
        let mut fl = 0u32;
        if client::fd_get(p, FD_PLAN_PAR_AWARE) != 0 {
            fl |= 1 << 0;
        }
        if client::fd_get(p, FD_PLAN_ASYNC) != 0 {
            fl |= 1 << 1;
        }
        if !out.init_plan.is_empty() {
            fl |= 1 << 2;
        }
        if fd_get(p, FD_PLAN_EXTPARAM) != 0 {
            fl |= 1 << 3;
        }
        if client::fd_get(p, FD_PLAN_QUAL) != 0 {
            fl |= 1 << 4;
        }
        let mut all_cte_or_any = true;
        let mut all_cte = true;
        for sp in out.init_plan.iter().flatten() {
            let sp = sp.as_ptr();
            let slt = client::fd_get(sp, FD_SP_SL_TYPE);
            if slt != PG_SL_CTE {
                all_cte = false;
                if !(slt == PG_SL_ANY && client::fd_get(sp, FD_SP_ARGS) == 0 && client::fd_get(sp, FD_SP_PARPARAM) == 0)
                {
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
        match pk {
            1..=3 => out.jointype = jo_jtype(client::fd_get(p, FD_PJOIN_TYPE)),
            7 => {
                out.scanrelid = client::fd_get(p, FD_SCAN_RELID) as u32;
                out.subplan = child(FD_SUBQ_SUBPLAN);
            }
            8 => {
                if client::fd_get(p, FD_RES_CONSTQUAL) != 0 {
                    fl |= 1 << 6;
                }
            }
            9 => {
                out.scanrelid = client::fd_get(p, FD_SCAN_RELID) as u32;
                out.cte_plan_id = client::fd_get(p, FD_CTESCAN_ID) as i32;
            }
            10 => {
                if client::fd_get(p, FD_PAGG_STRAT) == PG_AGG_PLAIN && client::fd_get(p, FD_PAGG_GSETS) == 0 {
                    fl |= 1 << 5;
                }
            }
            11 => {
                if client::fd_get(p, FD_WIN_START) != 0 || client::fd_get(p, FD_WIN_END) != 0 {
                    fl |= 1 << 7;
                }
            }
            17 | 25..=27 => out.scanrelid = client::fd_get(p, FD_SCAN_RELID) as u32,
            18 | 19 => {
                let (id_f, q_f, ob_f) = if pk == 18 {
                    (FD_IDX_ID, FD_IDX_QUAL, FD_IDX_ORDERBY)
                } else {
                    (FD_IDXONLY_ID, FD_IDXONLY_QUAL, FD_IDXONLY_ORDERBY)
                };
                out.scanrelid = client::fd_get(p, FD_SCAN_RELID) as u32;
                out.index_oid = client::fd_get(p, id_f) as u32;
                if client::fd_get(p, q_f) != 0 || client::fd_get(p, ob_f) != 0 {
                    fl |= 1 << 8;
                }
            }
            20 => {
                out.scanrelid = client::fd_get(p, FD_SCAN_RELID) as u32;
                out.children = list(FD_CSCAN_PLANS);
                out.custom_relids = unsafe { PgSet::from_raw(fd_ptr(p, FD_CSCAN_RELIDS).cast()) };
            }
            21 => out.children = list(FD_APP_PLANS),
            22 => out.children = list(FD_MAPP_PLANS),
            23 => out.children = list(FD_BAND_PLANS),
            24 => out.children = list(FD_BOR_PLANS),
            _ => {}
        }
        out.flags = fl;
        out
    }
    fn agg_sorted_drains_ok(&mut self, plan: Node<'p>) -> Result<bool, SiftError> {
        let Some(plan) = plan else { return Ok(false) };
        let p = plan.as_ptr();
        let targets = super::leaf::child(Some(plan), FD_PLAN_TLIST);
        let tlist = targets.map_or(ptr::null_mut(), PgRef::as_ptr);
        let ok = fd_get(p, FD_PAGG_STRAT) == PG_AGG_SORTED
            && fd_get(p, FD_PAGG_GSETS) == 0
            && checks::node_quiet(super::leaf::child(Some(plan), FD_PLAN_QUAL))? != 0
            && pg::ast_volatile(tlist)? == 0
            && pg::ast_subplans(tlist)? == 0;
        if !ok {
            return Ok(false);
        }
        for te in super::leaf::node_list(targets).iter() {
            let ex = super::leaf::child(te, super::leaf::FD_TE_EXPR);
            if pg::ast_agg(ex.map_or(ptr::null_mut(), PgRef::as_ptr))? == 0 && checks::node_quiet(ex)? == 0 {
                return Ok(false);
            }
        }
        Ok(true)
    }
    fn join_extra_quiet(&mut self, join: Node<'p>, hash_inner: Node<'p>) -> Result<bool, SiftError> {
        let Some(join) = join else { return Ok(false) };
        if let Some(hash_inner) = hash_inner {
            Ok(checks::node_quiet(super::leaf::child(Some(hash_inner), FD_HASH_KEYS))? != 0
                && checks::node_quiet(super::leaf::child(Some(join), FD_HJ_CLAUSES))? != 0
                && checks::node_quiet(super::leaf::child(Some(join), FD_HJ_KEYS))? != 0)
        } else {
            let (_, _, pk) = node_tags(join.as_ptr());
            Ok(checks::node_quiet(super::leaf::child(Some(join), FD_PJOIN_QUAL))? != 0
                && (pk != 2 || checks::node_quiet(super::leaf::child(Some(join), FD_MJ_CLAUSES))? != 0))
        }
    }
    fn merge_outer_keys_nonnull(&mut self, merge: Node<'p>, outer: Node<'p>) -> Result<bool, SiftError> {
        let Some(merge) = merge else { return Ok(false) };
        for &cl in p_list_slice(client::fd_ptr(merge.as_ptr(), FD_MJ_CLAUSES)) {
            let lhs = p_list_nth(read::op_args(cl).cast(), 0).cast::<PgNode>();
            if !expr_nonnull_rs(unsafe { PgRef::from_raw(lhs) }, outer)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
    fn root_outer_exprs_ok(&mut self, plan: Node<'p>, check_joinqual: bool) -> Result<bool, SiftError> {
        let Some(plan) = plan else { return Ok(false) };
        let p = plan.as_ptr();
        let q = fd_ptr(p, FD_PLAN_QUAL).cast::<PgNode>();
        let tl = fd_ptr(p, FD_PLAN_TLIST).cast::<PgNode>();
        let mut ok = pg::ast_volatile(q)? == 0
            && pg::ast_subplans(q)? == 0
            && pg::ast_volatile(tl)? == 0
            && pg::ast_subplans(tl)? == 0;
        if ok && check_joinqual {
            let jq = fd_ptr(p, FD_PJOIN_QUAL).cast::<PgNode>();
            ok = pg::ast_volatile(jq)? == 0 && pg::ast_subplans(jq)? == 0;
        }
        Ok(ok)
    }
    fn plan_subplan_ids(&mut self, plan: Node<'p>, include_initplan: bool) -> Result<Vec<i32>, SiftError> {
        let Some(plan) = plan else { return Ok(Vec::new()) };
        let p = plan.as_ptr();
        let mut ids = BTreeSet::new();
        let extra = match node_tags(p).2 {
            20 => Some(FD_CSCAN_EXPRS),
            1..=3 => Some(FD_PJOIN_QUAL),
            _ => None,
        };
        for field in [FD_PLAN_QUAL, FD_PLAN_TLIST].into_iter().chain(extra) {
            let expr = super::leaf::child(Some(plan), field);
            collect_subplans_rs(expr, &mut ids)?;
        }
        if include_initplan {
            for &sp in p_list_slice(fd_ptr(p, FD_PLAN_INIT)) {
                ids.insert(fd_get(sp, FD_SP_PLAN_ID) as i32);
            }
        }
        Ok(ids.into_iter().collect())
    }
    fn lookup_rel_ok(&mut self, rtable: Self::RTable, rti: u32, index_oid: u32) -> Result<bool, SiftError> {
        let Some(rte) = rti.checked_sub(1).and_then(|index| rtable.get(index as usize)) else { return Ok(false) };
        let rte = rte.as_ptr().cast::<PgNode>();
        let relid = read::rte_relid(crate::pg::planner_node(&rte));
        let relam = pg::relation_am(relid)?;
        if relam != PG_HEAP_AM_OID || rte_raises_itself_impl(crate::pg::planner_node(&rte))? {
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
        scan_origin_id_rs(rti.checked_sub(1).and_then(|index| rtable.get(index as usize)))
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
        init_plan.iter().flatten().map(|sp| fd_get(sp.as_ptr(), FD_SP_PLAN_ID) as i32).collect()
    }
    fn quiet_plan(&mut self, plan: Node<'p>) -> Result<bool, SiftError> {
        quiet_plan_rs(plan)
    }
    fn quiet_sort(&mut self, plan: Node<'p>) -> Result<bool, SiftError> {
        quiet_sort_rs(plan)
    }
    fn rte_raises_itself(&mut self, rte: Node<'p>) -> Result<bool, SiftError> {
        let Some(rte) = rte else { return Ok(false) };
        rte_raises_itself_impl(crate::pg::planner_node(&rte.as_ptr().cast()))
    }
    fn subplan_is_quiet(&mut self, stmt: Node<'p>, subplan: Node<'p>) -> Result<bool, SiftError> {
        Ok(checks::quiet_subplan(stmt, subplan)? != 0)
    }
}
