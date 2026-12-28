#![cfg(feature = "host-pg")]
use crate::plan::bridge::ir::pg_ptr;
use crate::plan::bridge::ir::ptr_u;
use crate::plan::bridge::pg_ast::{PgCteHost, pg_contain_volatile};
use crate::plan::cte::leaf::fd_ptr;
use crate::plan::cte::leaf::{
    FD_COALESCE_ARGS, FD_Q_LIMIT_CNT, FD_Q_LIMIT_OFF, FD_Q_TLIST, FD_Q_WCLAUSE, FD_RTE_FUNCS,
    FD_RTE_GROUPEXPRS, FD_RTE_TABLEFUNC, FD_RTE_VALUES, FD_SET_COMBINE_OP, FD_SL_SUBSELECT,
    FD_SL_TESTEXPR, FD_SL_TYPE, FD_TE_EXPR, FD_TE_SGREF, NK_COALESCE, NK_CONST, NK_DISTINCT,
    NK_JOIN, NK_OP, NK_QUERY, NK_SUBLINK, NK_VAR, PG_RTE_GROUP, PG_RTE_NAMEDTUPLESTORE,
    PG_RTE_RESULT, PG_RTE_TABLEFUNC, PG_SET_COMBINE_UNION, PG_SL_ANY, PL_FIRST_NORMAL_OID,
    QTW_IGNORE_CTE_SUBQUERIES, QTW_IGNORE_JOINALIASES, QTW_IGNORE_RT_SUBQUERIES, fd_get, node_tags,
    p_bms_member, p_list_len, p_list_nth, p_list_vec, pg_is_18_plus,
};
use crate::plan::cte::left::{
    run_left_column_nonconstant_rs, run_projection_source_rs, run_right_grouped_barrier_rs,
};
use crate::plan::cte::tree::{
    WalkCtrl, child_cols_read, make_null_const_like, walk_expr, walk_query,
};
use crate::plan::host::client;
use crate::plan::host::client::read;
use crate::plan::host::cte;
use crate::plan::host::cte::expressions;
use crate::plan::host::scope::shape::checks;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_plan_ir::cte::hoist_driver::run_has_agg_or_window;
use sift_plan_ir::cte::projection_driver::{
    CteProjectionHost, ProjExprWalkItems, ProjJoinEqInfo, ProjTleInfo, QueryFilterItems,
};
use sift_plan_ir::pg_ast::{PgAstRead, PgPtr};
use std::collections::BTreeSet;
impl CteProjectionHost for PgCteHost {
    fn tle_info(&self, te: PgPtr) -> ProjTleInfo {
        let p = te.raw.cast::<c_void>();
        let expr = read::tle_expr(p);
        ProjTleInfo {
            resno: read::tle_resno(p) as i16,
            resjunk: read::tle_resjunk(p) != 0,
            ressortgroupref: fd_get(p, FD_TE_SGREF) as u32,
            is_const: node_tags(expr.cast()).1 == NK_CONST,
            expr: PgPtr::new(expr),
        }
    }
    fn tle_expr_by_resno(&self, tlist: PgPtr, resno: i16) -> (bool, PgPtr) {
        let te = expressions::target_by_resno(tlist, resno as i64 as u64)
            .map(|p: PgPtr| p.raw.cast::<c_void>())
            .unwrap_or(ptr::null_mut());
        if te.is_null() {
            (false, PgPtr::default())
        } else {
            (true, PgPtr::new(read::tle_expr(te)))
        }
    }
    fn rte_extra_exprs(&self, rte: PgPtr) -> (PgPtr, PgPtr, PgPtr, PgPtr, bool) {
        let p = rte.raw.cast::<c_void>();
        let rk = read::rte_kind(p);
        let g = if pg_is_18_plus() && rk == PG_RTE_GROUP {
            fd_ptr(p, FD_RTE_GROUPEXPRS).cast::<PgNode>()
        } else {
            ptr::null_mut::<PgNode>()
        };
        let is_other = matches!(
            rk,
            PG_RTE_TABLEFUNC | PG_RTE_RESULT | PG_RTE_NAMEDTUPLESTORE
        );
        (
            PgPtr::new(fd_ptr(p, FD_RTE_FUNCS).cast::<PgNode>()),
            PgPtr::new(fd_ptr(p, FD_RTE_VALUES).cast::<PgNode>()),
            PgPtr::new(fd_ptr(p, FD_RTE_TABLEFUNC).cast::<PgNode>()),
            PgPtr::new(g),
            is_other,
        )
    }
    fn setop_is_union(&self, setop: PgPtr) -> bool {
        client::fd_get(setop.raw.cast(), FD_SET_COMBINE_OP) == PG_SET_COMBINE_UNION
    }
    fn expr_has_sublink(&mut self, n: PgPtr) -> Result<bool, SiftError> {
        Ok(expressions::has_sublink(n)? != 0)
    }
    fn var_nulling_has(&self, var: PgPtr, rti: u32) -> bool {
        p_bms_member(read::var_nulling(var.raw).cast(), rti as i32)
    }
    fn relids_in_jointree(&mut self, n: PgPtr) -> Result<BTreeSet<u32>, SiftError> {
        let bms = expressions::jointree_relids(n, 1)?.raw;
        Ok(self.bms_members(PgPtr::new(bms)).into_iter().collect())
    }
    fn and_clauses(&mut self, quals: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let lp = expressions::implicit_ands(quals)?.raw.cast::<c_void>();
        Ok(p_list_vec(lp.cast()).into_iter().map(pg_ptr).collect())
    }
    fn join_eq_info(&mut self, clause: PgPtr) -> Result<ProjJoinEqInfo, SiftError> {
        let ns = expressions::is_not(clause)? != 0;
        let inner = if ns {
            expressions::not_arg(clause)?.raw.cast::<c_void>()
        } else {
            clause.raw.cast::<c_void>()
        };
        let (_, k, _) = node_tags(inner.cast());
        let is_eq = if ns { k == NK_DISTINCT } else { k == NK_OP };
        if !is_eq {
            return Ok(ProjJoinEqInfo::default());
        }
        let args = read::op_args(inner).cast::<c_void>();
        if p_list_len(args.cast()) != 2 {
            return Ok(ProjJoinEqInfo {
                is_eq_op: true,
                ..ProjJoinEqInfo::default()
            });
        }
        let a0 = p_list_nth(args.cast(), 0);
        let a1 = p_list_nth(args.cast(), 1);
        let opno = read::op_no(inner) as u32;
        let mut hbv = false;
        if opno < PL_FIRST_NORMAL_OID
            && node_tags(a0.cast()).1 == NK_VAR
            && node_tags(a1.cast()).1 == NK_VAR
        {
            let t0 = expressions::expression_info(PgPtr::new(a0))?[0];
            hbv = (cte::operator_flags(u64::from(opno), t0)? & 2) != 0;
        }
        Ok(ProjJoinEqInfo {
            is_eq_op: true,
            hashjoinable_builtin_vars: hbv,
            arg0: PgPtr::new(a0),
            arg1: PgPtr::new(a1),
        })
    }
    fn left_column_nonconstant(
        &mut self,
        q: PgPtr,
        stack: &[PgPtr],
        var: PgPtr,
    ) -> Result<bool, SiftError> {
        let stk: Vec<u64> = stack.iter().copied().map(ptr_u).collect();
        run_left_column_nonconstant_rs((q.raw) as usize as u64, &stk, var.raw.cast())
    }
    fn projection_source(
        &mut self,
        q: PgPtr,
        stack: &[PgPtr],
        rti: u32,
        cross: bool,
    ) -> Result<bool, SiftError> {
        let stk: Vec<u64> = stack.iter().copied().map(ptr_u).collect();
        run_projection_source_rs((q.raw) as usize as u64, &stk, rti, cross)
    }
    fn right_grouped_barrier(
        &mut self,
        q: PgPtr,
        stack: &[PgPtr],
        node: PgPtr,
    ) -> Result<bool, SiftError> {
        let stk: Vec<u64> = stack.iter().copied().map(ptr_u).collect();
        run_right_grouped_barrier_rs(q.raw.cast(), &stk, node.raw.cast())
    }
    fn collect_proj_expr_items(
        &mut self,
        expr: PgPtr,
        want_coalesce: bool,
    ) -> Result<ProjExprWalkItems, SiftError> {
        let mut vars = Vec::new();
        let mut coalesce_pairs = Vec::new();
        let mut subqueries = Vec::new();
        walk_expr((expr.raw) as usize as u64, true, &mut |n| {
            let (_, k, _) = node_tags(n as usize as *mut sift_abi::PgNode);
            match k {
                NK_QUERY => {
                    subqueries.push(pg_ptr(n));
                    Ok(WalkCtrl::Skip)
                }
                NK_VAR => {
                    vars.push(pg_ptr(n));
                    Ok(WalkCtrl::Skip)
                }
                NK_COALESCE if want_coalesce => {
                    let args = fd_ptr(n as usize as *mut sift_abi::PgNode, FD_COALESCE_ARGS);
                    if p_list_len(args) == 2 {
                        let a0 = p_list_nth(args, 0);
                        let a1 = p_list_nth(args, 1);
                        if node_tags(a0.cast()).1 == NK_VAR && node_tags(a1.cast()).1 == NK_VAR {
                            coalesce_pairs.push((PgPtr::new(a0), PgPtr::new(a1)));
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
        let p = q.raw.cast::<c_void>();
        let mut out = Vec::new();
        for &f in &[FD_Q_TLIST, FD_Q_LIMIT_OFF, FD_Q_LIMIT_CNT, FD_Q_WCLAUSE] {
            let v = fd_get(p, f) as usize as *mut PgNode;
            if !v.is_null() {
                out.push(PgPtr::new(v));
            }
        }
        Ok(out)
    }
    fn cols_read(&mut self, q: PgPtr, rti: u32) -> Result<(bool, BTreeSet<i16>), SiftError> {
        let (members, all) = child_cols_read(
            q.raw.cast(),
            rti,
            true,
            ptr::null_mut(),
            ptr::null_mut(),
            false,
        )?;
        let cols = crate::plan::cte::body::take_members(self, members, |member| member as i16);
        Ok((all, cols))
    }
    fn expr_prunable_subq(&mut self, expr: PgPtr) -> Result<bool, SiftError> {
        Ok(!pg_contain_volatile(expr)? && expressions::returns_set(expr)? == 0)
    }
    fn expr_prunable_mat_cte(&mut self, expr: PgPtr) -> Result<bool, SiftError> {
        let p = expr.raw;
        Ok(checks::node_quiet(p.cast())? != 0
            && checks::unplanned_raises(p.cast())? == 0
            && expressions::returns_set(PgPtr::new(p))? == 0
            && expressions::has_sublink(PgPtr::new(p))? == 0
            && expressions::has_agg(PgPtr::new(p))? == 0
            && expressions::has_window(PgPtr::new(p))? == 0)
    }
    fn replace_te_with_null(&mut self, te: PgPtr) -> Result<(), SiftError> {
        let nc = make_null_const_like(read::tle_expr(te.raw))?;
        client::fd_set_ptr(te.raw.cast(), FD_TE_EXPR, nc);
        Ok(())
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
                let (_, k, _) = node_tags(x as usize as *mut sift_abi::PgNode);
                if k == NK_SUBLINK {
                    let is_any =
                        fd_get(x as usize as *mut sift_abi::PgNode, FD_SL_TYPE) == PG_SL_ANY;
                    let sub = PgPtr::new(
                        fd_ptr(x as usize as *mut sift_abi::PgNode, FD_SL_SUBSELECT)
                            .cast::<PgNode>(),
                    );
                    let test = PgPtr::new(
                        fd_ptr(x as usize as *mut sift_abi::PgNode, FD_SL_TESTEXPR)
                            .cast::<PgNode>(),
                    );
                    sublinks.push((is_any, sub, test));
                    visit_node((test.raw) as usize as u64, sublinks, joins)?;
                    return Ok(WalkCtrl::Skip);
                }
                if k == NK_JOIN {
                    joins.push(pg_ptr(x));
                }
                if k == NK_QUERY {
                    return Ok(WalkCtrl::Skip);
                }
                Ok(WalkCtrl::Recurse)
            })?;
            Ok(())
        }
        walk_query(
            q.raw.cast::<c_void>().cast(),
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
        Ok(checks::query_reads_rls(root)? != 0)
    }
}
