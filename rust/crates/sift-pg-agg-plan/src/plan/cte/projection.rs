#![cfg(feature = "host-pg")]

use crate::pg::{NodeOpt, opt_abi};
use crate::plan::bridge::pg_ast::{PgCteHost, pg_contain_volatile};
use crate::plan::cte::leaf::{
    NK_COALESCE, NK_CONST, NK_DISTINCT, NK_JOIN, NK_OP, NK_QUERY, NK_SUBLINK, NK_VAR, PG_RTE_GROUP,
    PG_RTE_NAMEDTUPLESTORE, PG_RTE_RESULT, PG_RTE_TABLEFUNC, PG_SET_COMBINE_UNION, PG_SL_ANY, PL_FIRST_NORMAL_OID,
    node_tags, p_bms_member,
};
use crate::plan::cte::left::{run_left_column_nonconstant_rs, run_projection_source_rs, run_right_grouped_barrier_rs};
use crate::plan::cte::tree::{WalkCtrl, child_cols_read, make_null_const_like};
use crate::plan::fields::{child, field, list_node, required, set_fields, typed};
use crate::plan::host::client::read;
use crate::plan::host::cte;
use crate::plan::host::cte::expressions;
use crate::plan::host::scope::shape::checks;
use sift_host::SiftError;
use sift_pg_sys::pg as sys;
use sift_plan_ir::cte::hoist_driver::run_has_agg_or_window;
use sift_plan_ir::cte::projection_driver::{
    CteProjectionHost, ProjExprWalkItems, ProjJoinEqInfo, ProjTleInfo, QueryFilterItems,
};
use sift_plan_ir::pg_ast::PgAstRead;
use std::collections::BTreeSet;
impl<'pg> CteProjectionHost for PgCteHost<'pg> {
    fn tle_info(&self, te: NodeOpt<'pg>) -> ProjTleInfo<NodeOpt<'pg>> {
        let Some(target) = typed::<sys::TargetEntry>(te) else { return ProjTleInfo::default() };
        let expr = opt_abi(target.expr());
        ProjTleInfo {
            resno: target.resno(),
            resjunk: target.resjunk(),
            ressortgroupref: target.ressortgroupref(),
            is_const: node_tags(expr.as_ptr().cast()).1 == NK_CONST,
            expr,
        }
    }
    fn tle_expr_by_resno(&self, tlist: NodeOpt<'pg>, resno: i16) -> (bool, NodeOpt<'pg>) {
        let te = expressions::target_by_resno(tlist, resno as i64 as u64).ok().flatten();
        (te.is_some(), child!(te, TargetEntry, expr))
    }
    fn rte_extra_exprs(&self, rte: NodeOpt<'pg>) -> (NodeOpt<'pg>, NodeOpt<'pg>, NodeOpt<'pg>, NodeOpt<'pg>, bool) {
        let Some(entry) = typed::<sys::RangeTblEntry>(rte) else { return Default::default() };
        let rk = entry.rtekind().0 as u64;
        let g = if rk == PG_RTE_GROUP { crate::plan::fields::group_expressions(rte) } else { None };
        let is_other = matches!(rk, PG_RTE_TABLEFUNC | PG_RTE_RESULT | PG_RTE_NAMEDTUPLESTORE);
        (list_node(entry.functions()), list_node(entry.values_lists()), opt_abi(entry.tablefunc()), g, is_other)
    }
    fn relids_in_jointree(&mut self, n: NodeOpt<'pg>) -> Result<BTreeSet<u32>, SiftError> {
        let bms_node = expressions::jointree_relids(n, 1)?;

        Ok(self.bms_members(bms_node).into_iter().collect())
    }
    fn and_clauses(&mut self, quals: NodeOpt<'pg>) -> Result<Vec<NodeOpt<'pg>>, SiftError> {
        Ok(expressions::implicit_ands(quals)?.iter().collect())
    }
    fn join_eq_info(&mut self, clause: NodeOpt<'pg>) -> Result<ProjJoinEqInfo<NodeOpt<'pg>>, SiftError> {
        let ns = expressions::is_not(clause)? != 0;
        let inner = if ns { expressions::not_arg(clause)? } else { clause };
        let (_, k, _) = node_tags(inner.as_ptr().cast());
        let is_eq = if ns { k == NK_DISTINCT } else { k == NK_OP };
        if !is_eq {
            return Ok(ProjJoinEqInfo::default());
        }
        let args = super::leaf::node_list(
            crate::pg::tagged(inner).and_then(|n| n.operator()).map(|(_, op)| op).and_then(|v| list_node(v.args())),
        );
        if args.len() != 2 {
            return Ok(ProjJoinEqInfo { is_eq_op: true, ..ProjJoinEqInfo::default() });
        }
        let a0 = args.get(0);
        let a1 = args.get(1);
        let opno = read::op_no(inner.as_ptr()) as u32;
        let mut hbv = false;
        if opno < PL_FIRST_NORMAL_OID
            && node_tags(a0.as_ptr().cast()).1 == NK_VAR
            && node_tags(a1.as_ptr().cast()).1 == NK_VAR
        {
            let t0 = expressions::expression_info(a0)?[0];
            hbv = (cte::operator_flags(u64::from(opno), t0)? & 2) != 0;
        }
        Ok(ProjJoinEqInfo { is_eq_op: true, hashjoinable_builtin_vars: hbv, arg0: a0, arg1: a1 })
    }
    fn left_column_nonconstant(
        &mut self,
        q: NodeOpt<'pg>,
        stack: &[NodeOpt<'pg>],
        var: NodeOpt<'pg>,
    ) -> Result<bool, SiftError> {
        run_left_column_nonconstant_rs(q, stack, var)
    }
    fn projection_source(
        &mut self,
        q: NodeOpt<'pg>,
        stack: &[NodeOpt<'pg>],
        rti: u32,
        cross: bool,
    ) -> Result<bool, SiftError> {
        run_projection_source_rs(q, stack, rti, cross)
    }
    fn right_grouped_barrier(
        &mut self,
        q: NodeOpt<'pg>,
        stack: &[NodeOpt<'pg>],
        node: NodeOpt<'pg>,
    ) -> Result<bool, SiftError> {
        run_right_grouped_barrier_rs(q, stack, node)
    }
    fn collect_proj_expr_items(
        &mut self,
        expr: NodeOpt<'pg>,
        want_coalesce: bool,
    ) -> Result<ProjExprWalkItems<NodeOpt<'pg>>, SiftError> {
        let mut vars = Vec::new();
        let mut coalesce_pairs = Vec::new();
        let mut subqueries = Vec::new();
        super::tree::visit_nodes(expr, None, |current, k| match k {
            NK_QUERY => {
                subqueries.push(current);
                Ok(WalkCtrl::Skip)
            }
            NK_VAR => {
                vars.push(current);
                Ok(WalkCtrl::Skip)
            }
            NK_COALESCE if want_coalesce => {
                let args = child!(current, CoalesceExpr, args);
                if self.list_len(args) == 2 {
                    let a0 = self.list_nth(args, 0);
                    let a1 = self.list_nth(args, 1);
                    if node_tags(a0.as_ptr()).1 == NK_VAR && node_tags(a1.as_ptr()).1 == NK_VAR {
                        coalesce_pairs.push((a0, a1));
                        return Ok(WalkCtrl::Skip);
                    }
                }
                Ok(WalkCtrl::Recurse)
            }
            _ => Ok(WalkCtrl::Recurse),
        })?;
        Ok(ProjExprWalkItems { vars, coalesce_pairs, subqueries })
    }
    fn collect_query_proj_exprs(&mut self, q: NodeOpt<'pg>) -> Result<Vec<NodeOpt<'pg>>, SiftError> {
        let mut out = Vec::new();
        let query = required::<sys::Query>(q)?;
        for v in [
            list_node(query.target_list()),
            opt_abi(query.limit_offset()),
            opt_abi(query.limit_count()),
            list_node(query.window_clause()),
        ] {
            if v.is_some() {
                out.push(v);
            }
        }
        Ok(out)
    }
    fn cols_read(&mut self, q: NodeOpt<'pg>, rti: u32) -> Result<(bool, BTreeSet<i16>), SiftError> {
        let (members, all) = child_cols_read(q, rti, true, None, None, false)?;
        let cols = crate::plan::cte::body::take_members(self, members, |member| member as i16);
        Ok((all, cols))
    }
    fn expr_prunable_mat_cte(&mut self, expr: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(checks::node_quiet(expr)? != 0
            && checks::unplanned_raises(expr)? == 0
            && expressions::returns_set(expr)? == 0
            && expressions::has_sublink(expr)? == 0
            && expressions::has_agg(expr)? == 0
            && expressions::has_window(expr)? == 0)
    }
    fn replace_te_with_null(&mut self, te: NodeOpt<'pg>) -> Result<(), SiftError> {
        let nc = make_null_const_like(child!(te, TargetEntry, expr))?;
        set_fields!(te.as_ptr(), TargetEntry, expr = nc.cast());
        Ok(())
    }
    fn collect_query_sublinks_and_joins(
        &mut self,
        q: NodeOpt<'pg>,
    ) -> Result<QueryFilterItems<NodeOpt<'pg>>, SiftError> {
        let mut sublinks = Vec::new();
        let mut joins = Vec::new();
        super::tree::query_parts(q, |node, kind| {
            if kind == NK_SUBLINK {
                let link = typed::<sys::SubLink>(node);
                sublinks.push((
                    link.map_or(0, |v| v.sub_link_type().0 as u64) == PG_SL_ANY,
                    opt_abi(link.and_then(|v| v.subselect())),
                    opt_abi(link.and_then(|v| v.testexpr())),
                ));
            } else if kind == NK_JOIN {
                joins.push(node);
            }
        })?;
        Ok(QueryFilterItems { sublinks, joins })
    }
    fn setop_is_union(&self, setop: NodeOpt<'pg>) -> bool {
        field!(setop, SetOperationStmt, op.0) as u64 == PG_SET_COMBINE_UNION
    }
    fn var_nulling_has(&self, var: NodeOpt<'pg>, rti: u32) -> bool {
        p_bms_member(read::var_nulling(var.as_ptr()).cast(), rti as i32)
    }
    fn expr_has_sublink(&mut self, n: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(expressions::has_sublink(n)? != 0)
    }
    fn expr_prunable_subq(&mut self, expr: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(!pg_contain_volatile(expr)? && expressions::returns_set(expr)? == 0)
    }
    fn has_agg_or_window(&mut self, q: NodeOpt<'pg>) -> Result<bool, SiftError> {
        run_has_agg_or_window(self, q, q, 16)
    }
    fn query_reads_rls(&mut self, root: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(checks::query_reads_rls(root)? != 0)
    }
}

use sift_pg_base::pg::borrow::PgRefOpt;
