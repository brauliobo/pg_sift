#![cfg(feature = "host-pg")]
use crate::ile::{keys_src, safety};
use crate::pg::{NodeOpt, opt_abi, planner_node};
use crate::plan::bridge::pg_ast::{PgCteHost, pg_list_from};
use crate::plan::cte::leaf::{
    NK_BOOL, NK_CASETEST, NK_CTE, NK_FROM, NK_JOIN, NK_LIST, NK_PARAM, NK_PHV, NK_QUERY, NK_RTE, NK_RTF, NK_SUBLINK,
    NK_TE, NK_VAR, PG_RELKIND_RELATION, PG_SET_COMBINE_UNION, PG_SL_ANY, PG_SL_EXISTS, QTW_EXAMINE_RTES_BEFORE,
    QTW_IGNORE_CTE_SUBQUERIES, QTW_IGNORE_JOINALIASES, QTW_IGNORE_RANGE_TABLE, p_list_free, p_list_vec,
};
use crate::plan::cte::read::run_cte_readers_raise_alike_rs;
use crate::plan::cte::tree::{WalkCtrl, visit_nodes};
use crate::plan::fields::{child, field, required, typed};
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::pg;
use crate::plan::host::scope::shape::checks;
use core::ffi::c_void;
use sift_host::SiftError;
use sift_pg_sys::pg as sys;
use sift_plan_ir::cte::hoist_driver::run_find_ancestors;
use sift_plan_ir::cte::scope_driver::{CteScopeHost, DimInputLeaves, DimQueryCheckItems, ScopeSublinkInfo};

pub(crate) fn collect_sublinks_for<'pg>(
    node: NodeOpt<'pg>,
    is_query: bool,
    is_rte: bool,
) -> Result<Vec<NodeOpt<'pg>>, SiftError> {
    let mode = if is_query {
        1
    } else if is_rte {
        2
    } else {
        0
    };
    checks::sublinks(node, mode)
}

impl<'pg> CteScopeHost for PgCteHost<'pg> {
    fn plain_scope_rel(&mut self, rte: NodeOpt<'pg>) -> Result<bool, SiftError> {
        let r = rte.as_ptr().cast::<c_void>();
        let Some(entry) = typed::<sys::RangeTblEntry>(rte) else { return Ok(false) };
        if u64::from(entry.relkind() as u8) != PG_RELKIND_RELATION
            || entry.tablesample().is_some()
            || !entry.security_quals().is_empty()
            || entry.lateral()
        {
            return Ok(false);
        }
        let relid = read::rte_relid(planner_node(&r.cast()));
        let has_sub = pg::has_subclass(relid)? != 0;
        let has_rls = safety::relid_has_rls_impl(relid as u32)?;
        Ok(!(entry.inh() && has_sub) && !has_rls)
    }
    fn sublink_info(&self, sl: NodeOpt<'pg>) -> ScopeSublinkInfo<NodeOpt<'pg>> {
        if sl.is_none() {
            return ScopeSublinkInfo::default();
        }
        let link = typed::<sys::SubLink>(sl);
        let t = link.map_or(0, |v| v.sub_link_type().0 as u64);
        ScopeSublinkInfo {
            is_any_or_exists: t == PG_SL_ANY || t == PG_SL_EXISTS,
            subselect: opt_abi(link.and_then(|v| v.subselect())),
            testexpr: opt_abi(link.and_then(|v| v.testexpr())),
        }
    }
    fn collect_sublinks(
        &mut self,
        node: NodeOpt<'pg>,
        is_query: bool,
        is_rte: bool,
    ) -> Result<Vec<NodeOpt<'pg>>, SiftError> {
        collect_sublinks_for(node, is_query, is_rte)
    }
    fn has_leader_only_call(&mut self, node: NodeOpt<'pg>, is_query: bool) -> Result<bool, SiftError> {
        let flags = is_query.then_some(QTW_IGNORE_RANGE_TABLE | QTW_IGNORE_CTE_SUBQUERIES);
        visit_nodes(node, flags, |current, kind| {
            if matches!(kind, NK_QUERY | NK_SUBLINK) {
                return Ok(WalkCtrl::Skip);
            }
            Ok(if expressions::leader_only(current)? != 0 { WalkCtrl::Stop } else { WalkCtrl::Recurse })
        })
    }
    fn tle_expr_by_resno(&self, tlist: NodeOpt<'pg>, resno: i16) -> NodeOpt<'pg> {
        let te = expressions::target_by_resno(tlist, resno as i64 as u64).ok().flatten()?;
        child!(Some(te), TargetEntry, expr)
    }
    fn dim_input_leaves(&mut self, expr: NodeOpt<'pg>) -> Result<DimInputLeaves<NodeOpt<'pg>>, SiftError> {
        let mut vars = Vec::new();
        let mut opaque = false;
        visit_nodes(expr, None, |n, k| {
            if k == NK_VAR {
                vars.push(n);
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
    fn dim_query_check_items(&mut self, q: NodeOpt<'pg>) -> Result<DimQueryCheckItems<NodeOpt<'pg>>, SiftError> {
        let sorts_or_derives_raise = checks::sorts_raise(q)? != 0 || checks::derives_raising(q)? != 0;
        let query = required::<sys::Query>(q)?;
        let lc = opt_abi(query.limit_count());
        let lo = opt_abi(query.limit_offset());
        let limit_count_raises = checks::limit_raises(lc)? != 0;
        let limit_offset_raises = checks::limit_raises(lo)? != 0;
        let mut rtes = Vec::new();
        let mut subqueries = Vec::new();
        let mut leaf_exprs = Vec::new();
        visit_nodes(q, Some(QTW_EXAMINE_RTES_BEFORE | QTW_IGNORE_JOINALIASES), |n, k| match k {
            NK_FROM | NK_JOIN | NK_LIST | NK_BOOL | NK_TE | NK_CTE | NK_RTF => Ok(WalkCtrl::Recurse),
            NK_QUERY => {
                subqueries.push(n);
                Ok(WalkCtrl::Skip)
            }
            NK_RTE => {
                rtes.push(n);
                Ok(WalkCtrl::Skip)
            }
            _ => {
                leaf_exprs.push(n);
                Ok(WalkCtrl::Skip)
            }
        })?;
        Ok(DimQueryCheckItems {
            sorts_or_derives_raise,
            limit_count: lc,
            limit_count_raises,
            limit_offset: lo,
            limit_offset_raises,
            rtes,
            subqueries,
            leaf_exprs,
        })
    }
    fn cte_ancestors(&mut self, top: NodeOpt<'pg>, q: NodeOpt<'pg>) -> Result<Vec<NodeOpt<'pg>>, SiftError> {
        let lp = run_find_ancestors(self, top, q)?;
        let out = p_list_vec(lp);
        p_list_free(lp);
        Ok(out)
    }
    fn readers_raise_alike_dim(
        &mut self,
        top: NodeOpt<'pg>,
        owner: NodeOpt<'pg>,
        cte: NodeOpt<'pg>,
        folded_cache: NodeOpt<'pg>,
        independent: &[NodeOpt<'pg>],
    ) -> Result<bool, SiftError> {
        let indep_list = pg_list_from(independent.iter().copied())?;
        let out = run_cte_readers_raise_alike_rs(
            top,
            owner,
            cte,
            folded_cache,
            3,
            0, // SIFT_CTE_READERS_DIMENSION
            indep_list,
            false,
            false,
            false,
            true,
            true,
        )?;
        p_list_free(indep_list);
        let ok = out.ok && out.fence_rtes.is_none() && out.deferred_fence_rtes.is_none();
        p_list_free(out.fence_rtes);
        p_list_free(out.deferred_fence_rtes);
        Ok(ok)
    }
    fn setop_is_union(&self, setop: NodeOpt<'pg>) -> bool {
        field!(setop, SetOperationStmt, op.0) as u64 == PG_SET_COMBINE_UNION
    }
    fn rel_scannable(&mut self, relid: u32) -> Result<bool, SiftError> {
        keys_src::rel_scannable_impl(relid)
    }
    fn query_has_outer_refs(&mut self, q: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(checks::query_outer_refs(q)? != 0)
    }
    fn query_expr_may_raise(&mut self, owner: NodeOpt<'pg>, node: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(checks::query_expr_raises(owner, node)? != 0)
    }
    fn cte_query_may_raise(&mut self, node: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(checks::query_raises(node)? != 0)
    }
    fn rte_raises_itself(&mut self, rte: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(checks::rte_raises(rte)? != 0)
    }
    fn query_qual_may_raise(&mut self, q: NodeOpt<'pg>, expr: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(checks::query_qual_raises(q, expr)? != 0)
    }
}

use sift_pg_base::pg::borrow::PgRefOpt;
