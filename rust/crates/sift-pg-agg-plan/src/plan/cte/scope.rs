//! Safe Rust adapter for `sift-plan-ir::cte_scope_driver`, backed by
//! `pl_cte_leaf`, `pl_cte_tree`, and direct Rust calls (zero C scope dispatcher).

#![cfg(feature = "host-pg")]

use crate::plan::host::pg;
use sift_host::SiftError;
use sift_plan_ir::cte::hoist_driver::run_find_ancestors;
use sift_plan_ir::cte::read_eval_driver::run_cte_inlined;
use sift_plan_ir::cte::read_eval_driver::run_cte_union_all;
use sift_plan_ir::cte::scope_driver::CteScopeHost;
use sift_plan_ir::cte::scope_driver::DimInputLeaves;
use sift_plan_ir::cte::scope_driver::DimQueryCheckItems;
use sift_plan_ir::cte::scope_driver::ScopeSublinkInfo;
use sift_plan_ir::pg_ast::PgPtr;

use crate::plan::bridge::pg_ast::PgCteHost;
use crate::plan::cte::leaf::{
    FD_Q_LIMIT_CNT, FD_Q_LIMIT_OFF, FD_RTE_INH, FD_RTE_LATERAL, FD_RTE_RELKIND, FD_RTE_SEC_QUALS,
    FD_RTE_TABLESAMPLE, FD_SET_COMBINE_OP, FD_SL_SUBSELECT, FD_SL_TESTEXPR, FD_SL_TYPE, NK_BOOL,
    NK_CASETEST, NK_CTE, NK_FROM, NK_JOIN, NK_LIST, NK_PARAM, NK_PHV, NK_QUERY, NK_RTE, NK_RTF,
    NK_SUBLINK, NK_TE, NK_VAR, PG_RELKIND_RELATION, PG_SET_COMBINE_UNION, PG_SL_ANY, PG_SL_EXISTS,
    QTW_EXAMINE_RTES_BEFORE, QTW_IGNORE_CTE_SUBQUERIES, QTW_IGNORE_JOINALIASES,
    QTW_IGNORE_RANGE_TABLE, fd_get, node_tags, p_list_free, p_list_vec, p_ptrs_to_list, pred,
};
use crate::plan::cte::read::{ReadersRaiseOut, run_cte_readers_raise_alike_rs};
use crate::plan::cte::tree::{WalkCtrl, walk_expr, walk_query};
use crate::plan::host::client::read;

fn leader_only_expr_walk(node: u64) -> Result<bool, SiftError> {
    walk_expr(node, true, &mut |n| {
        let (_, k, _) = node_tags(n);
        if k == NK_QUERY || k == NK_SUBLINK {
            return Ok(WalkCtrl::Skip);
        }
        if pred(40, n, 0, 0)? != 0 {
            return Ok(WalkCtrl::Stop);
        }
        Ok(WalkCtrl::Recurse)
    })
}

impl CteScopeHost for PgCteHost {
    fn plain_scope_rel(&mut self, rte: PgPtr) -> Result<bool, SiftError> {
        let r = rte.0;
        if fd_get(r, FD_RTE_RELKIND) != PG_RELKIND_RELATION
            || fd_get(r, FD_RTE_TABLESAMPLE) != 0
            || fd_get(r, FD_RTE_SEC_QUALS) != 0
            || fd_get(r, FD_RTE_LATERAL) != 0
        {
            return Ok(false);
        }
        let relid = read::rte_relid(r);
        let has_sub = pg::has_subclass(relid)? != 0;
        let has_rls = crate::ile::safety::relid_has_rls_impl(relid as u32)?;
        Ok(!(fd_get(r, FD_RTE_INH) != 0 && has_sub) && !has_rls)
    }

    fn rel_scannable(&mut self, relid: u32) -> Result<bool, SiftError> {
        crate::ile::keys_src::rel_scannable_impl(relid)
    }

    fn query_has_outer_refs(&mut self, q: PgPtr) -> Result<bool, SiftError> {
        Ok(pred(10, q.0, 0, 0)? != 0)
    }

    fn query_expr_may_raise(&mut self, owner: PgPtr, node: PgPtr) -> Result<bool, SiftError> {
        Ok(pred(5, owner.0, node.0, 0)? != 0)
    }

    fn cte_query_may_raise(&mut self, node: PgPtr) -> Result<bool, SiftError> {
        Ok(pred(15, node.0, 0, 0)? != 0)
    }

    fn cte_inlined(&mut self, cte: PgPtr) -> Result<bool, SiftError> {
        run_cte_inlined(self, cte)
    }

    fn cte_union_all(&mut self, setops: PgPtr) -> Result<bool, SiftError> {
        run_cte_union_all(self, setops)
    }

    fn setop_is_union(&self, setop: PgPtr) -> bool {
        fd_get(setop.0, FD_SET_COMBINE_OP) == PG_SET_COMBINE_UNION
    }

    fn sublink_info(&self, sl: PgPtr) -> ScopeSublinkInfo {
        if sl.is_null() {
            return ScopeSublinkInfo::default();
        }
        let t = fd_get(sl.0, FD_SL_TYPE);
        ScopeSublinkInfo {
            is_any_or_exists: t == PG_SL_ANY || t == PG_SL_EXISTS,
            subselect: PgPtr(fd_get(sl.0, FD_SL_SUBSELECT)),
            testexpr: PgPtr(fd_get(sl.0, FD_SL_TESTEXPR)),
        }
    }

    fn collect_sublinks(
        &mut self,
        node: PgPtr,
        is_query: bool,
        is_rte: bool,
    ) -> Result<Vec<PgPtr>, SiftError> {
        let mode = if is_query {
            1
        } else if is_rte {
            2
        } else {
            0
        };
        let lp = pred(39, node.0, mode, 0)?;
        Ok(p_list_vec(lp).into_iter().map(PgPtr).collect())
    }

    fn has_leader_only_call(&mut self, node: PgPtr, is_query: bool) -> Result<bool, SiftError> {
        if is_query {
            walk_query(
                node.0,
                QTW_IGNORE_RANGE_TABLE | QTW_IGNORE_CTE_SUBQUERIES,
                true,
                &mut |n| {
                    let (_, k, _) = node_tags(n);
                    if k == NK_QUERY || k == NK_SUBLINK {
                        return Ok(WalkCtrl::Skip);
                    }
                    if pred(40, n, 0, 0)? != 0 {
                        return Ok(WalkCtrl::Stop);
                    }
                    Ok(WalkCtrl::Recurse)
                },
            )
        } else {
            leader_only_expr_walk(node.0)
        }
    }

    fn tle_expr_by_resno(&self, tlist: PgPtr, resno: i16) -> PgPtr {
        let te = pred(105, tlist.0, resno as i64 as u64, 0).unwrap_or(0);
        PgPtr(if te != 0 { read::tle_expr(te) } else { 0 })
    }

    fn dim_input_leaves(&mut self, expr: PgPtr) -> Result<DimInputLeaves, SiftError> {
        let mut vars = Vec::new();
        let mut opaque = false;
        walk_expr(expr.0, true, &mut |n| {
            let (_, k, _) = node_tags(n);
            if k == NK_VAR {
                vars.push(PgPtr(n));
                return Ok(WalkCtrl::Skip);
            }
            if matches!(k, NK_QUERY | NK_PARAM | NK_CASETEST | NK_PHV) {
                opaque = true;
                return Ok(WalkCtrl::Stop);
            }
            Ok(WalkCtrl::Recurse)
        })?;
        Ok(DimInputLeaves { opaque, vars })
    }

    fn dim_query_check_items(&mut self, q: PgPtr) -> Result<DimQueryCheckItems, SiftError> {
        let p = q.0;
        let sorts_or_derives_raise = pred(7, p, 0, 0)? != 0 || pred(8, p, 0, 0)? != 0;
        let lc = fd_get(p, FD_Q_LIMIT_CNT);
        let lo = fd_get(p, FD_Q_LIMIT_OFF);
        let limit_count_raises = pred(20, lc, 0, 0)? != 0;
        let limit_offset_raises = pred(20, lo, 0, 0)? != 0;
        let mut rtes = Vec::new();
        let mut subqueries = Vec::new();
        let mut leaf_exprs = Vec::new();
        walk_query(
            p,
            QTW_EXAMINE_RTES_BEFORE | QTW_IGNORE_JOINALIASES,
            true,
            &mut |n| {
                let (_, k, _) = node_tags(n);
                match k {
                    NK_FROM | NK_JOIN | NK_LIST | NK_BOOL | NK_TE | NK_CTE | NK_RTF => {
                        Ok(WalkCtrl::Recurse)
                    }
                    NK_QUERY => {
                        subqueries.push(PgPtr(n));
                        Ok(WalkCtrl::Skip)
                    }
                    NK_RTE => {
                        rtes.push(PgPtr(n));
                        Ok(WalkCtrl::Skip)
                    }
                    _ => {
                        leaf_exprs.push(PgPtr(n));
                        Ok(WalkCtrl::Skip)
                    }
                }
            },
        )?;
        Ok(DimQueryCheckItems {
            sorts_or_derives_raise,
            limit_count: PgPtr(lc),
            limit_count_raises,
            limit_offset: PgPtr(lo),
            limit_offset_raises,
            rtes,
            subqueries,
            leaf_exprs,
        })
    }

    fn rte_raises_itself(&mut self, rte: PgPtr) -> Result<bool, SiftError> {
        Ok(pred(21, rte.0, 0, 0)? != 0)
    }

    fn query_qual_may_raise(&mut self, q: PgPtr, expr: PgPtr) -> Result<bool, SiftError> {
        Ok(pred(6, q.0, expr.0, 0)? != 0)
    }

    fn cte_ancestors(&mut self, top: PgPtr, q: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let lp = run_find_ancestors(self, top, q)?;
        let out = p_list_vec(lp.0).into_iter().map(PgPtr).collect();
        p_list_free(lp.0);
        Ok(out)
    }

    fn readers_raise_alike_dim(
        &mut self,
        top: PgPtr,
        owner: PgPtr,
        cte: PgPtr,
        folded_cache: PgPtr,
        independent: &[PgPtr],
    ) -> Result<bool, SiftError> {
        let raw: Vec<u64> = independent.iter().map(|p| p.0).collect();
        let indep_list = p_ptrs_to_list(&raw)?;
        let out: ReadersRaiseOut = run_cte_readers_raise_alike_rs(
            top.0,
            owner.0,
            cte.0,
            folded_cache.0,
            3, // SIFT_CTE_READERS_DIMENSION
            0,
            indep_list,
            false,
            false,
            false,
            true,
            true,
        )?;
        p_list_free(indep_list);
        let ok = out.ok && out.fence_rtes == 0 && out.deferred_fence_rtes == 0;
        p_list_free(out.fence_rtes);
        p_list_free(out.deferred_fence_rtes);
        Ok(ok)
    }
}
