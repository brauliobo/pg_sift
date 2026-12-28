#![cfg(feature = "host-pg")]
use crate::ile::keys_src;
use crate::ile::safety;
use crate::plan::bridge::ir::pg_ptr;
use crate::plan::bridge::pg_ast::PgCteHost;
use crate::plan::bridge::pg_ast::pg_list_from;
use crate::plan::cte::leaf::fd_ptr;
use crate::plan::cte::leaf::{
    FD_Q_LIMIT_CNT, FD_Q_LIMIT_OFF, FD_RTE_INH, FD_RTE_LATERAL, FD_RTE_RELKIND, FD_RTE_SEC_QUALS,
    FD_RTE_TABLESAMPLE, FD_SET_COMBINE_OP, FD_SL_SUBSELECT, FD_SL_TESTEXPR, FD_SL_TYPE, NK_BOOL,
    NK_CASETEST, NK_CTE, NK_FROM, NK_JOIN, NK_LIST, NK_PARAM, NK_PHV, NK_QUERY, NK_RTE, NK_RTF,
    NK_SUBLINK, NK_TE, NK_VAR, PG_RELKIND_RELATION, PG_SET_COMBINE_UNION, PG_SL_ANY, PG_SL_EXISTS,
    QTW_EXAMINE_RTES_BEFORE, QTW_IGNORE_CTE_SUBQUERIES, QTW_IGNORE_JOINALIASES,
    QTW_IGNORE_RANGE_TABLE, fd_get, node_tags, p_list_free, p_list_vec,
};
use crate::plan::cte::read::{ReadersRaiseOut, run_cte_readers_raise_alike_rs};
use crate::plan::cte::tree::{WalkCtrl, walk_expr, walk_query};
use crate::plan::host::client;
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::pg;
use crate::plan::host::scope::shape::checks;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_plan_ir::cte::hoist_driver::run_find_ancestors;
use sift_plan_ir::cte::read_eval_driver::{run_cte_inlined, run_cte_union_all};
use sift_plan_ir::cte::scope_driver::{
    CteScopeHost, DimInputLeaves, DimQueryCheckItems, ScopeSublinkInfo,
};
use sift_plan_ir::pg_ast::PgPtr;
fn leader_only_expr_walk(node: *mut PgNode) -> Result<bool, SiftError> {
    walk_expr((node) as usize as u64, true, &mut |n| {
        let (_, k, _) = node_tags(n as usize as *mut PgNode);
        if k == NK_QUERY || k == NK_SUBLINK {
            return Ok(WalkCtrl::Skip);
        }
        if expressions::leader_only(pg_ptr(n))? != 0 {
            return Ok(WalkCtrl::Stop);
        }
        Ok(WalkCtrl::Recurse)
    })
}
impl CteScopeHost for PgCteHost {
    fn plain_scope_rel(&mut self, rte: PgPtr) -> Result<bool, SiftError> {
        let r = rte.raw.cast::<c_void>();
        if fd_get(r, FD_RTE_RELKIND) != PG_RELKIND_RELATION
            || !fd_ptr(r, FD_RTE_TABLESAMPLE).is_null()
            || fd_get(r, FD_RTE_SEC_QUALS) != 0
            || fd_get(r, FD_RTE_LATERAL) != 0
        {
            return Ok(false);
        }
        let relid = read::rte_relid(r);
        let has_sub = pg::has_subclass(relid)? != 0;
        let has_rls = safety::relid_has_rls_impl(relid as u32)?;
        Ok(!(fd_get(r, FD_RTE_INH) != 0 && has_sub) && !has_rls)
    }
    fn rel_scannable(&mut self, relid: u32) -> Result<bool, SiftError> {
        keys_src::rel_scannable_impl(relid)
    }
    fn query_has_outer_refs(&mut self, q: PgPtr) -> Result<bool, SiftError> {
        Ok(checks::query_outer_refs(q.raw.cast())? != 0)
    }
    fn query_expr_may_raise(&mut self, owner: PgPtr, node: PgPtr) -> Result<bool, SiftError> {
        Ok(checks::query_expr_raises(owner, node)? != 0)
    }
    fn cte_query_may_raise(&mut self, node: PgPtr) -> Result<bool, SiftError> {
        Ok(checks::query_raises(node.raw.cast())? != 0)
    }
    fn cte_inlined(&mut self, cte: PgPtr) -> Result<bool, SiftError> {
        run_cte_inlined(self, cte)
    }
    fn cte_union_all(&mut self, setops: PgPtr) -> Result<bool, SiftError> {
        run_cte_union_all(self, setops)
    }
    fn setop_is_union(&self, setop: PgPtr) -> bool {
        client::fd_get(setop.raw.cast(), FD_SET_COMBINE_OP) == PG_SET_COMBINE_UNION
    }
    fn sublink_info(&self, sl: PgPtr) -> ScopeSublinkInfo {
        if sl.is_null() {
            return ScopeSublinkInfo::default();
        }
        let t = client::fd_get(sl.raw.cast(), FD_SL_TYPE);
        ScopeSublinkInfo {
            is_any_or_exists: t == PG_SL_ANY || t == PG_SL_EXISTS,
            subselect: super::leaf::child(sl, FD_SL_SUBSELECT),
            testexpr: super::leaf::child(sl, FD_SL_TESTEXPR),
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
        let lp = checks::sublinks(node.raw.cast(), mode)?;
        Ok(p_list_vec(lp).into_iter().map(pg_ptr).collect())
    }
    fn has_leader_only_call(&mut self, node: PgPtr, is_query: bool) -> Result<bool, SiftError> {
        if is_query {
            walk_query(
                node.raw.cast::<c_void>().cast(),
                QTW_IGNORE_RANGE_TABLE | QTW_IGNORE_CTE_SUBQUERIES,
                true,
                &mut |n| {
                    let (_, k, _) = node_tags(n as usize as *mut PgNode);
                    if k == NK_QUERY || k == NK_SUBLINK {
                        return Ok(WalkCtrl::Skip);
                    }
                    if expressions::leader_only(pg_ptr(n))? != 0 {
                        return Ok(WalkCtrl::Stop);
                    }
                    Ok(WalkCtrl::Recurse)
                },
            )
        } else {
            leader_only_expr_walk(node.raw.cast())
        }
    }
    fn tle_expr_by_resno(&self, tlist: PgPtr, resno: i16) -> PgPtr {
        let te = expressions::target_by_resno(tlist, resno as i64 as u64)
            .map(|p: PgPtr| p.raw.cast::<c_void>())
            .unwrap_or(ptr::null_mut());
        PgPtr::new(if !te.is_null() {
            read::tle_expr(te)
        } else {
            ptr::null_mut::<PgNode>()
        })
    }
    fn dim_input_leaves(&mut self, expr: PgPtr) -> Result<DimInputLeaves, SiftError> {
        let mut vars = Vec::new();
        let mut opaque = false;
        walk_expr((expr.raw) as usize as u64, true, &mut |n| {
            let (_, k, _) = node_tags(n as usize as *mut PgNode);
            if k == NK_VAR {
                vars.push(pg_ptr(n));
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
        let p = q.raw;
        let sorts_or_derives_raise =
            checks::sorts_raise(PgPtr::new(p))? != 0 || checks::derives_raising(p.cast())? != 0;
        let lc = fd_ptr(p, FD_Q_LIMIT_CNT).cast::<PgNode>();
        let lo = fd_ptr(p, FD_Q_LIMIT_OFF).cast::<PgNode>();
        let limit_count_raises = checks::limit_raises(PgPtr::new(lc))? != 0;
        let limit_offset_raises = checks::limit_raises(PgPtr::new(lo))? != 0;
        let mut rtes = Vec::new();
        let mut subqueries = Vec::new();
        let mut leaf_exprs = Vec::new();
        walk_query(
            p.cast::<c_void>().cast(),
            QTW_EXAMINE_RTES_BEFORE | QTW_IGNORE_JOINALIASES,
            true,
            &mut |n| {
                let (_, k, _) = node_tags(n as usize as *mut PgNode);
                match k {
                    NK_FROM | NK_JOIN | NK_LIST | NK_BOOL | NK_TE | NK_CTE | NK_RTF => {
                        Ok(WalkCtrl::Recurse)
                    }
                    NK_QUERY => {
                        subqueries.push(pg_ptr(n));
                        Ok(WalkCtrl::Skip)
                    }
                    NK_RTE => {
                        rtes.push(pg_ptr(n));
                        Ok(WalkCtrl::Skip)
                    }
                    _ => {
                        leaf_exprs.push(pg_ptr(n));
                        Ok(WalkCtrl::Skip)
                    }
                }
            },
        )?;
        Ok(DimQueryCheckItems {
            sorts_or_derives_raise,
            limit_count: PgPtr::new(lc),
            limit_count_raises,
            limit_offset: PgPtr::new(lo),
            limit_offset_raises,
            rtes,
            subqueries,
            leaf_exprs,
        })
    }
    fn rte_raises_itself(&mut self, rte: PgPtr) -> Result<bool, SiftError> {
        Ok(checks::rte_raises(rte)? != 0)
    }
    fn query_qual_may_raise(&mut self, q: PgPtr, expr: PgPtr) -> Result<bool, SiftError> {
        Ok(checks::query_qual_raises(q, expr)? != 0)
    }
    fn cte_ancestors(&mut self, top: PgPtr, q: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let lp = run_find_ancestors(self, top, q)?;
        let out = client::ptr_list_vec(lp.raw.cast())
            .into_iter()
            .map(pg_ptr)
            .collect();
        p_list_free(lp.raw.cast());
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
        let indep_list = pg_list_from(independent.iter().copied())?
            .raw
            .cast::<c_void>();
        let out: ReadersRaiseOut = run_cte_readers_raise_alike_rs(
            crate::plan::cte::read::RunCteReadersRaiseAlikeRsArgs { top: top.raw, owner: owner.raw, cte: cte.raw, folded_cache: folded_cache.raw.cast::<c_void>(), proof: 3, max_copies: // SIFT_CTE_READERS_DIMENSION
            0, safe_queries: indep_list.cast::<PgNode>(), force_where_raises: false, has_fj_out: false, want_mb: false, want_fr: true, want_dr: true },
        )?;
        p_list_free(indep_list.cast());
        let ok = out.ok && out.fence_rtes == 0 && out.deferred_fence_rtes == 0;
        p_list_free(out.fence_rtes as usize as *mut PgNode);
        p_list_free(out.deferred_fence_rtes as usize as *mut PgNode);
        Ok(ok)
    }
}
