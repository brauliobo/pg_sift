#![cfg(feature = "host-pg")]
use crate::plan::bridge::pg_ast::{PgCteHost, pg_contain_volatile};
use crate::plan::cte::join_pin::scan_origin_id_rs;
use crate::plan::cte::leaf::fd_ptr;
use crate::plan::cte::leaf::{
    FD_ALTSP_PLANS, FD_APP_PLANS, FD_BAND_PLANS, FD_BOR_PLANS, FD_COALESCE_ARGS, FD_CSCAN_EXPRS,
    FD_CSCAN_PLANS, FD_CSCAN_RELIDS, FD_CTESCAN_ID, FD_HASH_KEYS, FD_HJ_CLAUSES, FD_HJ_KEYS,
    FD_IDX_ID, FD_IDX_ORDERBY, FD_IDX_QUAL, FD_IDXONLY_ID, FD_IDXONLY_ORDERBY, FD_IDXONLY_QUAL,
    FD_ISORT_SORT, FD_MAPP_PLANS, FD_MJ_CLAUSES, FD_PAGG_GSETS, FD_PAGG_STRAT, FD_PJOIN_QUAL,
    FD_PJOIN_TYPE, FD_PLAN_ASYNC, FD_PLAN_EXTPARAM, FD_PLAN_INIT, FD_PLAN_LEFT, FD_PLAN_PAR_AWARE,
    FD_PLAN_QUAL, FD_PLAN_RIGHT, FD_PLAN_TLIST, FD_PSTMT_RTABLE, FD_PSTMT_SUBPLANS, FD_PSTMT_TREE,
    FD_RELABEL_ARG, FD_RES_CONSTQUAL, FD_SCAN_RELID, FD_SORT_COLIDX, FD_SORT_NCOLS, FD_SORT_OPS,
    FD_SP_ARGS, FD_SP_PARPARAM, FD_SP_PLAN_ID, FD_SP_SL_TYPE, FD_SUBQ_SUBPLAN, FD_WIN_END,
    FD_WIN_START, NK_ALTSUBPLAN, NK_COALESCE, NK_CONST, NK_RELABEL, NK_SUBPLAN, NK_VAR,
    PG_AGG_PLAIN, PG_AGG_SORTED, PG_BTREE_AM_OID, PG_HEAP_AM_OID, PG_JOIN_ANTI, PG_JOIN_FULL,
    PG_JOIN_INNER, PG_JOIN_LEFT, PG_JOIN_RIGHT, PG_JOIN_SEMI, PG_SL_ANY, PG_SL_CTE,
    PL_FIRST_NORMAL_OID, arr_get, fd_addr, fd_get, join_origins_ref, node_tags, p_list_nth,
    p_list_slice,
};
use crate::plan::cte::tree::{WalkCtrl, walk_expr};
use crate::plan::host::client;
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::pg;
use crate::plan::host::scope::shape::checks;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_plan_ir::cte::join_order_driver::{
    CteJoinOrderHost, JoOriginInfo, JoPlanInfo, JoStmtInfo,
};
use sift_plan_ir::pg_ast::PgPtr;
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
fn quiet_plan_rs(p: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    Ok(checks::node_quiet(fd_ptr(p, FD_PLAN_QUAL))? != 0
        && checks::node_quiet(fd_ptr(p, FD_PLAN_TLIST))? != 0)
}
fn quiet_sort_rs(plan: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    let (_, _, pk) = node_tags(plan);
    let sort = if pk == 6 {
        fd_addr(plan, FD_ISORT_SORT)
    } else {
        plan
    };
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
        let te = expressions::target_by_resno(PgPtr::new(tlist), col as i64 as u64)?
            .raw
            .cast::<sift_abi::PgNode>();
        let ty = expressions::expression_info(PgPtr::new(read::tle_expr(te)))?[0];
        if checks::user_compared(ty)? != 0 {
            return Ok(false);
        }
    }
    quiet_plan_rs(sort)
}
fn expr_nonnull_rs(
    n: *mut sift_abi::PgNode,
    input: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    pg::ast_check_stack()?;
    let (_, k, _) = node_tags(n);
    if k == NK_CONST {
        return Ok(read::const_isnull(n) == 0);
    }
    if k == NK_RELABEL {
        return expr_nonnull_rs(fd_ptr(n, FD_RELABEL_ARG), input);
    }
    if k == NK_COALESCE {
        for &arg in p_list_slice(fd_ptr(n, FD_COALESCE_ARGS)) {
            if expr_nonnull_rs(arg as usize as *mut sift_abi::PgNode, input)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    if k == NK_VAR && !input.is_null() {
        let att = read::var_attno(n) as i16;
        let te = if att > 0 {
            expressions::target_by_resno(
                PgPtr::new(fd_ptr(input, FD_PLAN_TLIST).cast::<PgNode>()),
                att as i64 as u64,
            )?
            .raw
            .cast::<sift_abi::PgNode>()
        } else {
            ptr::null_mut::<c_void>().cast()
        };
        if !te.is_null() {
            let (_, _, ipk) = node_tags(input);
            let child = if ipk == 5 && quiet_sort_rs(input)? {
                fd_ptr(input, FD_PLAN_LEFT)
            } else if ipk == 7 && fd_get(input, FD_PLAN_QUAL) == 0 && quiet_plan_rs(input)? {
                fd_ptr(input, FD_SUBQ_SUBPLAN)
            } else {
                ptr::null_mut::<c_void>().cast()
            };
            return expr_nonnull_rs(read::tle_expr(te).cast(), child);
        }
    }
    Ok(false)
}
fn collect_subplans_rs(
    expr: *mut sift_abi::PgNode,
    ids: &mut BTreeSet<i32>,
) -> Result<(), SiftError> {
    walk_expr((expr) as usize as u64, true, &mut |n| {
        let (_, k, _) = node_tags(n as usize as *mut sift_abi::PgNode);
        if k == NK_SUBPLAN {
            ids.insert(fd_get(n as usize as *mut sift_abi::PgNode, FD_SP_PLAN_ID) as i32);
            return Ok(WalkCtrl::Skip);
        }
        if k == NK_ALTSUBPLAN {
            for &sp in p_list_slice(fd_ptr(n as usize as *mut sift_abi::PgNode, FD_ALTSP_PLANS)) {
                ids.insert(fd_get(sp as usize as *mut sift_abi::PgNode, FD_SP_PLAN_ID) as i32);
            }
            return Ok(WalkCtrl::Skip);
        }
        Ok(WalkCtrl::Recurse)
    })?;
    Ok(())
}
impl CteJoinOrderHost for PgCteHost {
    fn stmt_info(&self, stmt: PgPtr) -> JoStmtInfo {
        if stmt.is_null() {
            return JoStmtInfo::default();
        }
        JoStmtInfo {
            plan_tree: super::leaf::child(stmt, FD_PSTMT_TREE),
            rtable: super::leaf::child(stmt, FD_PSTMT_RTABLE),
            subplans: super::leaf::child(stmt, FD_PSTMT_SUBPLANS),
        }
    }
    fn plan_info(&self, plan: PgPtr) -> JoPlanInfo {
        let mut out = JoPlanInfo::default();
        if plan.is_null() {
            return out;
        }
        let p = plan.raw.cast();
        let (raw_tag, _, pk, _, _) = client::node_tags(p, false);
        out.raw_tag = raw_tag as i32;
        out.kind = if pk <= 27 { pk } else { 0 };
        out.jointype = 6;
        out.lefttree = super::leaf::child(plan, FD_PLAN_LEFT);
        out.righttree = super::leaf::child(plan, FD_PLAN_RIGHT);
        out.init_plan = super::leaf::child(plan, FD_PLAN_INIT);
        let mut fl = 0u32;
        if client::fd_get(p, FD_PLAN_PAR_AWARE) != 0 {
            fl |= 1 << 0;
        }
        if client::fd_get(p, FD_PLAN_ASYNC) != 0 {
            fl |= 1 << 1;
        }
        if !out.init_plan.is_null() {
            fl |= 1 << 2;
        }
        if !super::leaf::child(plan, FD_PLAN_EXTPARAM).is_null() {
            fl |= 1 << 3;
        }
        if client::fd_get(p, FD_PLAN_QUAL) != 0 {
            fl |= 1 << 4;
        }
        let mut all_cte_or_any = true;
        let mut all_cte = true;
        for &sp in client::ptr_list_ptrs(out.init_plan.raw.cast()) {
            let slt = client::fd_get(sp, FD_SP_SL_TYPE);
            if slt != PG_SL_CTE {
                all_cte = false;
                if !(slt == PG_SL_ANY
                    && client::fd_get(sp, FD_SP_ARGS) == 0
                    && client::fd_get(sp, FD_SP_PARPARAM) == 0)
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
                out.subplan = super::leaf::child(plan, FD_SUBQ_SUBPLAN);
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
                if client::fd_get(p, FD_PAGG_STRAT) == PG_AGG_PLAIN
                    && client::fd_get(p, FD_PAGG_GSETS) == 0
                {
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
                out.children = super::leaf::child(plan, FD_CSCAN_PLANS);
                out.custom_relids = super::leaf::child(plan, FD_CSCAN_RELIDS);
            }
            21 => out.children = super::leaf::child(plan, FD_APP_PLANS),
            22 => out.children = super::leaf::child(plan, FD_MAPP_PLANS),
            23 => out.children = super::leaf::child(plan, FD_BAND_PLANS),
            24 => out.children = super::leaf::child(plan, FD_BOR_PLANS),
            _ => {}
        }
        out.flags = fl;
        out
    }
    fn quiet_plan(&mut self, plan: PgPtr) -> Result<bool, SiftError> {
        quiet_plan_rs(plan.raw.cast())
    }
    fn quiet_sort(&mut self, plan: PgPtr) -> Result<bool, SiftError> {
        quiet_sort_rs(plan.raw.cast())
    }
    fn agg_sorted_drains_ok(&mut self, plan: PgPtr) -> Result<bool, SiftError> {
        let p = plan.raw.cast::<sift_abi::PgNode>();
        let tlist = fd_ptr(p, FD_PLAN_TLIST).cast::<PgNode>();
        let ok = fd_get(p, FD_PAGG_STRAT) == PG_AGG_SORTED
            && fd_get(p, FD_PAGG_GSETS) == 0
            && checks::node_quiet(fd_ptr(p, FD_PLAN_QUAL))? != 0
            && !pg_contain_volatile(PgPtr::new(tlist))?
            && expressions::has_subplans(PgPtr::new(tlist))? == 0;
        if !ok {
            return Ok(false);
        }
        for &te in p_list_slice(tlist.cast()) {
            let ex = read::tle_expr(te as usize as *mut sift_abi::PgNode);
            if expressions::has_agg(PgPtr::new(ex))? == 0 && checks::node_quiet(ex.cast())? == 0 {
                return Ok(false);
            }
        }
        Ok(true)
    }
    fn join_extra_quiet(&mut self, join: PgPtr, hash_inner: PgPtr) -> Result<bool, SiftError> {
        if !hash_inner.is_null() {
            Ok(
                checks::node_quiet(client::fd_ptr(hash_inner.raw.cast(), FD_HASH_KEYS))? != 0
                    && checks::node_quiet(client::fd_ptr(join.raw.cast(), FD_HJ_CLAUSES))? != 0
                    && checks::node_quiet(client::fd_ptr(join.raw.cast(), FD_HJ_KEYS))? != 0,
            )
        } else {
            let (_, _, pk) = node_tags(join.raw.cast());
            Ok(
                checks::node_quiet(client::fd_ptr(join.raw.cast(), FD_PJOIN_QUAL))? != 0
                    && (pk != 2
                        || checks::node_quiet(client::fd_ptr(join.raw.cast(), FD_MJ_CLAUSES))?
                            != 0),
            )
        }
    }
    fn merge_outer_keys_nonnull(&mut self, merge: PgPtr, outer: PgPtr) -> Result<bool, SiftError> {
        for &cl in p_list_slice(client::fd_ptr(merge.raw.cast(), FD_MJ_CLAUSES)) {
            let lhs = p_list_nth(
                read::op_args(cl as usize as *mut sift_abi::PgNode).cast(),
                0,
            )
            .cast::<sift_abi::PgNode>();
            if !expr_nonnull_rs(lhs, outer.raw.cast())? {
                return Ok(false);
            }
        }
        Ok(true)
    }
    fn root_outer_exprs_ok(
        &mut self,
        plan: PgPtr,
        check_joinqual: bool,
    ) -> Result<bool, SiftError> {
        let p = plan.raw.cast::<sift_abi::PgNode>();
        let q = fd_ptr(p, FD_PLAN_QUAL).cast::<PgNode>();
        let tl = fd_ptr(p, FD_PLAN_TLIST).cast::<PgNode>();
        let mut ok = !pg_contain_volatile(PgPtr::new(q))?
            && expressions::has_subplans(PgPtr::new(q))? == 0
            && !pg_contain_volatile(PgPtr::new(tl))?
            && expressions::has_subplans(PgPtr::new(tl))? == 0;
        if ok && check_joinqual {
            let jq = fd_ptr(p, FD_PJOIN_QUAL).cast::<PgNode>();
            ok = !pg_contain_volatile(PgPtr::new(jq))?
                && expressions::has_subplans(PgPtr::new(jq))? == 0;
        }
        Ok(ok)
    }
    fn plan_subplan_ids(
        &mut self,
        plan: PgPtr,
        include_initplan: bool,
    ) -> Result<Vec<i32>, SiftError> {
        let p = plan.raw.cast::<sift_abi::PgNode>();
        let mut ids = BTreeSet::new();
        collect_subplans_rs(fd_ptr(p, FD_PLAN_QUAL), &mut ids)?;
        collect_subplans_rs(fd_ptr(p, FD_PLAN_TLIST), &mut ids)?;
        if include_initplan {
            for &sp in p_list_slice(fd_ptr(p, FD_PLAN_INIT)) {
                ids.insert(fd_get(sp as usize as *mut sift_abi::PgNode, FD_SP_PLAN_ID) as i32);
            }
        }
        let (_, _, pk) = node_tags(p);
        if pk == 20 {
            collect_subplans_rs(fd_ptr(p, FD_CSCAN_EXPRS), &mut ids)?;
        } else if matches!(pk, 1..=3) {
            collect_subplans_rs(fd_ptr(p, FD_PJOIN_QUAL), &mut ids)?;
        }
        Ok(ids.into_iter().collect())
    }
    fn initplan_ids(&self, init_plan: PgPtr) -> Vec<i32> {
        client::ptr_list_vec(init_plan.raw.cast())
            .into_iter()
            .map(|sp| fd_get(sp as usize as *mut sift_abi::PgNode, FD_SP_PLAN_ID) as i32)
            .collect()
    }
    fn lookup_rel_ok(
        &mut self,
        rtable: PgPtr,
        rti: u32,
        index_oid: u32,
    ) -> Result<bool, SiftError> {
        let rte = p_list_nth(rtable.raw.cast(), (rti as usize).saturating_sub(1));
        let relid = read::rte_relid(rte);
        let relam = pg::relation_am(relid)?;
        if relam != PG_HEAP_AM_OID || checks::rte_raises(PgPtr::new(rte))? != 0 {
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
    fn rte_raises_itself(&mut self, rte: PgPtr) -> Result<bool, SiftError> {
        Ok(checks::rte_raises(rte)? != 0)
    }
    fn subplan_is_quiet(&mut self, stmt: PgPtr, subplan: PgPtr) -> Result<bool, SiftError> {
        Ok(checks::quiet_subplan(stmt.raw.cast(), subplan.raw.cast())? != 0)
    }
    fn scan_origin_id(&self, rtable: PgPtr, rti: u32) -> i32 {
        let rte = p_list_nth(rtable.raw.cast(), (rti as usize).saturating_sub(1))
            .cast::<sift_abi::PgNode>();
        scan_origin_id_rs(rte)
    }
    fn origin_info(&self, origins: PgPtr, scan_id: i32) -> JoOriginInfo {
        if scan_id < 0 {
            return JoOriginInfo::default();
        }
        let Some(o) = join_origins_ref(origins) else {
            return JoOriginInfo::default();
        };
        let Some(so) = o.scans.get(scan_id as usize) else {
            return JoOriginInfo::default();
        };
        JoOriginInfo {
            valid: true,
            has_cte: !so.cte.is_null(),
            cte_id: so.cte_id,
            rte: so.rte,
            in_raising: o.raising_ctes.contains(&so.cte_id),
            in_nonempty_quiet: o.nonempty_quiet_ctes.contains(&so.cte_id),
            in_quiet_lookups: o.quiet_lookups.contains(&scan_id),
        }
    }
}
