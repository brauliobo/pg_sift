//! Safe Rust adapter for `sift-plan-ir::cte_projection_driver`, backed by
//! `pl_cte_leaf`, `pl_cte_tree`, and direct Rust calls (zero C proj dispatcher).

#![cfg(feature = "host-pg")]

use crate::plan::host::cte;
use std::collections::BTreeSet;

use sift_host::SiftError;
use sift_plan_ir::cte::hoist_driver::run_has_agg_or_window;
use sift_plan_ir::cte::projection_driver::CteProjectionHost;
use sift_plan_ir::cte::projection_driver::ProjExprWalkItems;
use sift_plan_ir::cte::projection_driver::ProjJoinEqInfo;
use sift_plan_ir::cte::projection_driver::ProjTleInfo;
use sift_plan_ir::cte::projection_driver::QueryFilterItems;
use sift_plan_ir::pg_ast::{PgAstRead, PgPtr};

use crate::plan::bridge::pg_ast::PgCteHost;
use crate::plan::bridge::pg_ast::pg_contain_volatile;
use crate::plan::cte::leaf::{
    FD_COALESCE_ARGS, FD_Q_LIMIT_CNT, FD_Q_LIMIT_OFF, FD_Q_TLIST, FD_Q_WCLAUSE, FD_RTE_FUNCS,
    FD_RTE_GROUPEXPRS, FD_RTE_TABLEFUNC, FD_RTE_VALUES, FD_SET_COMBINE_OP, FD_SL_SUBSELECT,
    FD_SL_TESTEXPR, FD_SL_TYPE, FD_TE_EXPR, FD_TE_SGREF, NK_COALESCE, NK_CONST, NK_DISTINCT,
    NK_JOIN, NK_OP, NK_QUERY, NK_SUBLINK, NK_VAR, PG_RTE_GROUP, PG_RTE_NAMEDTUPLESTORE,
    PG_RTE_RESULT, PG_RTE_TABLEFUNC, PG_SET_COMBINE_UNION, PG_SL_ANY, PL_FIRST_NORMAL_OID,
    QTW_IGNORE_CTE_SUBQUERIES, QTW_IGNORE_JOINALIASES, QTW_IGNORE_RT_SUBQUERIES, fd_get, fd_set,
    node_tags, p_bms_free, p_bms_member, p_list_len, p_list_nth, p_list_vec, pg_is_18_plus, pred,
};
use crate::plan::cte::left::{
    run_left_column_nonconstant_rs, run_projection_source_rs, run_right_grouped_barrier_rs,
};
use crate::plan::cte::tree::{
    WalkCtrl, child_cols_read, make_null_const_like, walk_expr, walk_query,
};
use crate::plan::host::client::read;

impl CteProjectionHost for PgCteHost {
    fn tle_info(&self, te: PgPtr) -> ProjTleInfo {
        let p = te.0;
        let expr = read::tle_expr(p);
        ProjTleInfo {
            resno: read::tle_resno(p) as i16,
            resjunk: read::tle_resjunk(p) != 0,
            ressortgroupref: fd_get(p, FD_TE_SGREF) as u32,
            is_const: node_tags(expr).1 == NK_CONST,
            expr: PgPtr(expr),
        }
    }

    fn tle_expr_by_resno(&self, tlist: PgPtr, resno: i16) -> (bool, PgPtr) {
        let te = pred(105, tlist.0, resno as i64 as u64, 0).unwrap_or(0);
        if te == 0 {
            (false, PgPtr::default())
        } else {
            (true, PgPtr(read::tle_expr(te)))
        }
    }

    fn rte_extra_exprs(&self, rte: PgPtr) -> (PgPtr, PgPtr, PgPtr, PgPtr, bool) {
        let p = rte.0;
        let rk = read::rte_kind(p);
        let g = if pg_is_18_plus() && rk == PG_RTE_GROUP {
            fd_get(p, FD_RTE_GROUPEXPRS)
        } else {
            0
        };
        let is_other = matches!(
            rk,
            PG_RTE_TABLEFUNC | PG_RTE_RESULT | PG_RTE_NAMEDTUPLESTORE
        );
        (
            PgPtr(fd_get(p, FD_RTE_FUNCS)),
            PgPtr(fd_get(p, FD_RTE_VALUES)),
            PgPtr(fd_get(p, FD_RTE_TABLEFUNC)),
            PgPtr(g),
            is_other,
        )
    }

    fn setop_is_union(&self, setop: PgPtr) -> bool {
        fd_get(setop.0, FD_SET_COMBINE_OP) == PG_SET_COMBINE_UNION
    }

    fn expr_has_sublink(&mut self, n: PgPtr) -> Result<bool, SiftError> {
        Ok(pred(111, n.0, 0, 0)? != 0)
    }

    fn var_nulling_has(&self, var: PgPtr, rti: u32) -> bool {
        p_bms_member(read::var_nulling(var.0), rti as i32)
    }

    fn relids_in_jointree(&mut self, n: PgPtr) -> Result<BTreeSet<u32>, SiftError> {
        let bms = pred(46, n.0, 1, 0)?;
        Ok(self.bms_members(PgPtr(bms)).into_iter().collect())
    }

    fn and_clauses(&mut self, quals: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let lp = pred(102, quals.0, 0, 0)?;
        Ok(p_list_vec(lp).into_iter().map(PgPtr).collect())
    }

    fn join_eq_info(&mut self, clause: PgPtr) -> Result<ProjJoinEqInfo, SiftError> {
        let ns = pred(114, clause.0, 0, 0)? != 0;
        let inner = if ns {
            pred(115, clause.0, 0, 0)?
        } else {
            clause.0
        };
        let (_, k, _) = node_tags(inner);
        let is_eq = if ns { k == NK_DISTINCT } else { k == NK_OP };
        if !is_eq {
            return Ok(ProjJoinEqInfo::default());
        }
        let args = read::op_args(inner);
        if p_list_len(args) != 2 {
            return Ok(ProjJoinEqInfo {
                is_eq_op: true,
                ..ProjJoinEqInfo::default()
            });
        }
        let a0 = p_list_nth(args, 0);
        let a1 = p_list_nth(args, 1);
        let opno = read::op_no(inner) as u32;
        let mut hbv = false;
        if opno < PL_FIRST_NORMAL_OID && node_tags(a0).1 == NK_VAR && node_tags(a1).1 == NK_VAR {
            let t0 = pred(71, a0, 0, 0)?;
            hbv = (cte::operator_flags(u64::from(opno), t0)? & 2) != 0;
        }
        Ok(ProjJoinEqInfo {
            is_eq_op: true,
            hashjoinable_builtin_vars: hbv,
            arg0: PgPtr(a0),
            arg1: PgPtr(a1),
        })
    }

    fn left_column_nonconstant(
        &mut self,
        q: PgPtr,
        stack: &[PgPtr],
        var: PgPtr,
    ) -> Result<bool, SiftError> {
        let stk: Vec<u64> = stack.iter().map(|p| p.0).collect();
        run_left_column_nonconstant_rs(q.0, &stk, var.0)
    }

    fn projection_source(
        &mut self,
        q: PgPtr,
        stack: &[PgPtr],
        rti: u32,
        cross: bool,
    ) -> Result<bool, SiftError> {
        let stk: Vec<u64> = stack.iter().map(|p| p.0).collect();
        run_projection_source_rs(q.0, &stk, rti, cross)
    }

    fn right_grouped_barrier(
        &mut self,
        q: PgPtr,
        stack: &[PgPtr],
        node: PgPtr,
    ) -> Result<bool, SiftError> {
        let stk: Vec<u64> = stack.iter().map(|p| p.0).collect();
        run_right_grouped_barrier_rs(q.0, &stk, node.0)
    }

    fn collect_proj_expr_items(
        &mut self,
        expr: PgPtr,
        want_coalesce: bool,
    ) -> Result<ProjExprWalkItems, SiftError> {
        let mut vars = Vec::new();
        let mut coalesce_pairs = Vec::new();
        let mut subqueries = Vec::new();
        walk_expr(expr.0, true, &mut |n| {
            let (_, k, _) = node_tags(n);
            match k {
                NK_QUERY => {
                    subqueries.push(PgPtr(n));
                    Ok(WalkCtrl::Skip)
                }
                NK_VAR => {
                    vars.push(PgPtr(n));
                    Ok(WalkCtrl::Skip)
                }
                NK_COALESCE if want_coalesce => {
                    let args = fd_get(n, FD_COALESCE_ARGS);
                    if p_list_len(args) == 2 {
                        let a0 = p_list_nth(args, 0);
                        let a1 = p_list_nth(args, 1);
                        if node_tags(a0).1 == NK_VAR && node_tags(a1).1 == NK_VAR {
                            coalesce_pairs.push((PgPtr(a0), PgPtr(a1)));
                            return Ok(WalkCtrl::Skip);
                        }
                    }
                    Ok(WalkCtrl::Recurse)
                }
                _ => Ok(WalkCtrl::Recurse),
            }
        })?;
        Ok(ProjExprWalkItems {
            vars,
            coalesce_pairs,
            subqueries,
        })
    }

    fn collect_query_proj_exprs(&mut self, q: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let p = q.0;
        let mut out = Vec::new();
        for &f in &[FD_Q_TLIST, FD_Q_LIMIT_OFF, FD_Q_LIMIT_CNT, FD_Q_WCLAUSE] {
            let v = fd_get(p, f);
            if v != 0 {
                out.push(PgPtr(v));
            }
        }
        Ok(out)
    }

    fn cols_read(&mut self, q: PgPtr, rti: u32) -> Result<(bool, BTreeSet<i16>), SiftError> {
        let (bms, all) = child_cols_read(q.0, rti, true, 0, 0, false)?;
        let cols = self
            .bms_members(PgPtr(bms))
            .into_iter()
            .map(|x| x as i16)
            .collect();
        p_bms_free(bms);
        Ok((all, cols))
    }

    fn expr_prunable_subq(&mut self, expr: PgPtr) -> Result<bool, SiftError> {
        Ok(!pg_contain_volatile(expr)? && pred(4, expr.0, 0, 0)? == 0)
    }

    fn expr_prunable_mat_cte(&mut self, expr: PgPtr) -> Result<bool, SiftError> {
        let p = expr.0;
        Ok(pred(22, p, 0, 0)? != 0
            && pred(25, p, 0, 0)? == 0
            && pred(4, p, 0, 0)? == 0
            && pred(111, p, 0, 0)? == 0
            && pred(1, p, 0, 0)? == 0
            && pred(3, p, 0, 0)? == 0)
    }

    fn replace_te_with_null(&mut self, te: PgPtr) -> Result<(), SiftError> {
        let nc = make_null_const_like(read::tle_expr(te.0))?;
        fd_set(te.0, FD_TE_EXPR, nc)
    }

    fn has_agg_or_window(&mut self, q: PgPtr) -> Result<bool, SiftError> {
        run_has_agg_or_window(self, q, q, 16)
    }

    fn collect_query_sublinks_and_joins(
        &mut self,
        q: PgPtr,
    ) -> Result<QueryFilterItems, SiftError> {
        let mut sublinks = Vec::new();
        let mut joins = Vec::new();
        fn visit_node(
            n: u64,
            sublinks: &mut Vec<(bool, PgPtr, PgPtr)>,
            joins: &mut Vec<PgPtr>,
        ) -> Result<(), SiftError> {
            walk_expr(n, true, &mut |x| {
                let (_, k, _) = node_tags(x);
                if k == NK_SUBLINK {
                    let is_any = fd_get(x, FD_SL_TYPE) == PG_SL_ANY;
                    let sub = PgPtr(fd_get(x, FD_SL_SUBSELECT));
                    let test = PgPtr(fd_get(x, FD_SL_TESTEXPR));
                    sublinks.push((is_any, sub, test));
                    visit_node(test.0, sublinks, joins)?;
                    return Ok(WalkCtrl::Skip);
                }
                if k == NK_JOIN {
                    joins.push(PgPtr(x));
                }
                if k == NK_QUERY {
                    return Ok(WalkCtrl::Skip);
                }
                Ok(WalkCtrl::Recurse)
            })?;
            Ok(())
        }
        walk_query(
            q.0,
            QTW_IGNORE_JOINALIASES | QTW_IGNORE_RT_SUBQUERIES | QTW_IGNORE_CTE_SUBQUERIES,
            true,
            &mut |x| {
                visit_node(x, &mut sublinks, &mut joins)?;
                Ok(WalkCtrl::Skip)
            },
        )?;
        Ok(QueryFilterItems { sublinks, joins })
    }

    fn query_reads_rls(&mut self, root: PgPtr) -> Result<bool, SiftError> {
        Ok(pred(11, root.0, 0, 0)? != 0)
    }
}
