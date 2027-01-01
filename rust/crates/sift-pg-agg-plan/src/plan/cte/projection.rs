#![cfg(feature = "host-pg")]
use crate::pg::NodeOpt;
use crate::pg::borrow_node;
use crate::plan::bridge::ir::ptr_u;
use crate::plan::bridge::pg_ast::{NodePtr, PgCteHost, pg_contain_volatile};
use crate::plan::cte::leaf::{
    FD_COALESCE_ARGS, FD_Q_LIMIT_CNT, FD_Q_LIMIT_OFF, FD_Q_TLIST, FD_Q_WCLAUSE, FD_RTE_FUNCS, FD_RTE_GROUPEXPRS,
    FD_RTE_TABLEFUNC, FD_RTE_VALUES, FD_SET_COMBINE_OP, FD_SL_SUBSELECT, FD_SL_TESTEXPR, FD_SL_TYPE, FD_TE_EXPR,
    FD_TE_SGREF, NK_COALESCE, NK_CONST, NK_DISTINCT, NK_JOIN, NK_OP, NK_QUERY, NK_SUBLINK, NK_VAR, PG_RTE_GROUP,
    PG_RTE_NAMEDTUPLESTORE, PG_RTE_RESULT, PG_RTE_TABLEFUNC, PG_SET_COMBINE_UNION, PG_SL_ANY, PL_FIRST_NORMAL_OID,
    QTW_IGNORE_CTE_SUBQUERIES, QTW_IGNORE_JOINALIASES, QTW_IGNORE_RT_SUBQUERIES, fd_get, fd_ptr, node_tags,
    p_bms_member, p_list_len, p_list_nth, p_list_vec, pg_is_18_plus,
};
use crate::plan::cte::left::{run_left_column_nonconstant_rs, run_projection_source_rs, run_right_grouped_barrier_rs};
use crate::plan::cte::tree::{WalkCtrl, child_cols_read, make_null_const_like, walk_expr, walk_query};
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::{client, cte};
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_plan_ir::cte::hoist_driver::run_has_agg_or_window;
use sift_plan_ir::cte::projection_driver::{
    CteProjectionHost, ProjExprWalkItems, ProjJoinEqInfo, ProjTleInfo, QueryFilterItems,
};
use sift_plan_ir::pg_ast::PgAstRead;
use std::collections::BTreeSet;
impl<'pg> CteProjectionHost for PgCteHost<'pg> {
    fn tle_info(&self, te: NodeOpt<'pg>) -> ProjTleInfo<NodeOpt<'pg>> {
        let p = te.cast::<c_void>();
        let expr = read::tle_expr(p);
        ProjTleInfo {
            resno: read::tle_resno(p) as i16,
            resjunk: read::tle_resjunk(p) != 0,
            ressortgroupref: fd_get(p.cast(), FD_TE_SGREF) as u32,
            is_const: node_tags(expr.cast()).1 == NK_CONST,
            expr: unsafe { borrow_node(expr) },
        }
    }
    fn tle_expr_by_resno(&self, tlist: NodeOpt<'pg>, resno: i16) -> (bool, NodeOpt<'pg>) {
        let te = expressions::target_by_resno(tlist, resno as i64 as u64)
            .map(|p: NodeOpt<'_>| p.cast::<c_void>())
            .unwrap_or(ptr::null_mut());
        if te.is_null() { (false, None) } else { (true, unsafe { borrow_node(read::tle_expr(te)) }) }
    }
    fn rte_extra_exprs(&self, rte: NodeOpt<'pg>) -> (NodeOpt<'pg>, NodeOpt<'pg>, NodeOpt<'pg>, NodeOpt<'pg>, bool) {
        let p = rte.cast::<c_void>();
        let rk = read::rte_kind(p);
        let g = if pg_is_18_plus() && rk == PG_RTE_GROUP {
            fd_ptr(p.cast(), FD_RTE_GROUPEXPRS).cast::<PgNode>()
        } else {
            ptr::null_mut::<PgNode>()
        };
        let is_other = matches!(rk, PG_RTE_TABLEFUNC | PG_RTE_RESULT | PG_RTE_NAMEDTUPLESTORE);
        (
            unsafe { borrow_node(fd_ptr(p.cast(), FD_RTE_FUNCS).cast::<PgNode>()) },
            unsafe { borrow_node(fd_ptr(p.cast(), FD_RTE_VALUES).cast::<PgNode>()) },
            unsafe { borrow_node(fd_ptr(p.cast(), FD_RTE_TABLEFUNC).cast::<PgNode>()) },
            unsafe { borrow_node(g) },
            is_other,
        )
    }
    fn relids_in_jointree(&mut self, n: NodeOpt<'pg>) -> Result<BTreeSet<u32>, SiftError> {
        let bms_node = expressions::jointree_relids(n, 1)?;

        Ok(self.bms_members(bms_node).into_iter().collect())
    }
    fn and_clauses(&mut self, quals: NodeOpt<'pg>) -> Result<Vec<NodeOpt<'pg>>, SiftError> {
        let lp_node = expressions::implicit_ands(quals)?;

        Ok(p_list_vec(lp_node))
    }
    fn join_eq_info(&mut self, clause: NodeOpt<'pg>) -> Result<ProjJoinEqInfo<NodeOpt<'pg>>, SiftError> {
        let ns = expressions::is_not(clause)? != 0;
        let inner = if ns { expressions::not_arg(clause)?.cast::<c_void>() } else { clause.cast::<c_void>() };
        let (_, k, _) = node_tags(inner.cast());
        let is_eq = if ns { k == NK_DISTINCT } else { k == NK_OP };
        if !is_eq {
            return Ok(ProjJoinEqInfo::default());
        }
        let args = read::op_args(inner).cast::<c_void>();
        if p_list_len(args.cast()) != 2 {
            return Ok(ProjJoinEqInfo { is_eq_op: true, ..ProjJoinEqInfo::default() });
        }
        let a0 = p_list_nth(args.cast(), 0);
        let a1 = p_list_nth(args.cast(), 1);
        let opno = read::op_no(inner) as u32;
        let mut hbv = false;
        if opno < PL_FIRST_NORMAL_OID && node_tags(a0.cast()).1 == NK_VAR && node_tags(a1.cast()).1 == NK_VAR {
            let t0 = expressions::expression_info(unsafe { borrow_node(a0) })?[0];
            hbv = (cte::operator_flags(u64::from(opno), t0)? & 2) != 0;
        }
        Ok(ProjJoinEqInfo {
            is_eq_op: true,
            hashjoinable_builtin_vars: hbv,
            arg0: unsafe { borrow_node(a0) },
            arg1: unsafe { borrow_node(a1) },
        })
    }
    fn left_column_nonconstant(
        &mut self,
        q: NodeOpt<'pg>,
        stack: &[NodeOpt<'pg>],
        var: NodeOpt<'pg>,
    ) -> Result<bool, SiftError> {
        let stk: Vec<u64> = stack.iter().copied().map(ptr_u).collect();
        run_left_column_nonconstant_rs(crate::plan::join::pg::u64_p(q.node()), &stk, var)
    }
    fn projection_source(
        &mut self,
        q: NodeOpt<'pg>,
        stack: &[NodeOpt<'pg>],
        rti: u32,
        cross: bool,
    ) -> Result<bool, SiftError> {
        let stk: Vec<u64> = stack.iter().copied().map(ptr_u).collect();
        run_projection_source_rs((q.node()) as usize as u64, &stk, rti, cross)
    }
    fn right_grouped_barrier(
        &mut self,
        q: NodeOpt<'pg>,
        stack: &[NodeOpt<'pg>],
        node: NodeOpt<'pg>,
    ) -> Result<bool, SiftError> {
        let stk: Vec<u64> = stack.iter().copied().map(ptr_u).collect();
        run_right_grouped_barrier_rs(q, &stk, node)
    }
    fn collect_proj_expr_items(
        &mut self,
        expr: NodeOpt<'pg>,
        want_coalesce: bool,
    ) -> Result<ProjExprWalkItems<NodeOpt<'pg>>, SiftError> {
        let mut vars = Vec::new();
        let mut coalesce_pairs = Vec::new();
        let mut subqueries = Vec::new();
        walk_expr(expr.node(), true, &mut |n| {
            let (_, k, _) = node_tags(n);
            match k {
                NK_QUERY => {
                    subqueries.push(unsafe { borrow_node(n) });
                    Ok(WalkCtrl::Skip)
                }
                NK_VAR => {
                    vars.push(unsafe { borrow_node(n) });
                    Ok(WalkCtrl::Skip)
                }
                NK_COALESCE if want_coalesce => {
                    let args = fd_ptr(n, FD_COALESCE_ARGS);
                    if p_list_len(args) == 2 {
                        let a0 = p_list_nth(args, 0);
                        let a1 = p_list_nth(args, 1);
                        if node_tags(a0).1 == NK_VAR && node_tags(a1).1 == NK_VAR {
                            coalesce_pairs.push((unsafe { borrow_node(a0) }, unsafe { borrow_node(a1) }));
                            return Ok(WalkCtrl::Skip);
                        }
                    }
                    Ok(WalkCtrl::Recurse)
                }
                _ => Ok(WalkCtrl::Recurse),
            }
        })?;
        Ok(ProjExprWalkItems { vars, coalesce_pairs, subqueries })
    }
    fn collect_query_proj_exprs(&mut self, q: NodeOpt<'pg>) -> Result<Vec<NodeOpt<'pg>>, SiftError> {
        let p = q.node();
        let mut out = Vec::new();
        for &f in &[FD_Q_TLIST, FD_Q_LIMIT_OFF, FD_Q_LIMIT_CNT, FD_Q_WCLAUSE] {
            let v = fd_ptr(p, f);
            if !v.is_null() {
                out.push(unsafe { borrow_node(v) });
            }
        }
        Ok(out)
    }
    fn cols_read(&mut self, q: NodeOpt<'pg>, rti: u32) -> Result<(bool, BTreeSet<i16>), SiftError> {
        let (members, all) = child_cols_read(q, rti, true, None, None, false)?;
        let cols = crate::plan::cte::body::take_members(self, unsafe { borrow_node(members) }, |member| member as i16);
        Ok((all, cols))
    }
    fn expr_prunable_mat_cte(&mut self, expr: NodeOpt<'pg>) -> Result<bool, SiftError> {
        let p = expr.node();
        Ok(checks::node_quiet(p.cast())? != 0
            && checks::unplanned_raises(p.cast())? == 0
            && expressions::returns_set(expr)? == 0
            && expressions::has_sublink(expr)? == 0
            && expressions::has_agg(expr)? == 0
            && expressions::has_window(expr)? == 0)
    }
    fn replace_te_with_null(&mut self, te: NodeOpt<'pg>) -> Result<(), SiftError> {
        let nc = make_null_const_like(unsafe { borrow_node(read::tle_expr(te.node())) })?;
        client::fd_set_ptr(te.cast(), FD_TE_EXPR, nc);
        Ok(())
    }
    fn collect_query_sublinks_and_joins(
        &mut self,
        q: NodeOpt<'pg>,
    ) -> Result<QueryFilterItems<NodeOpt<'pg>>, SiftError> {
        let mut sublinks = Vec::new();
        let mut joins = Vec::new();
        fn visit_node<'pg>(
            n: NodeOpt<'pg>,
            sublinks: &mut Vec<(bool, NodeOpt<'pg>, NodeOpt<'pg>)>,
            joins: &mut Vec<NodeOpt<'pg>>,
        ) -> Result<(), SiftError> {
            walk_expr(n.node(), true, &mut |x| {
                let (_, k, _) = node_tags(x);
                if k == NK_SUBLINK {
                    let is_any = fd_get(x, FD_SL_TYPE) == PG_SL_ANY;
                    let sub = unsafe { borrow_node(fd_ptr(x, FD_SL_SUBSELECT)) };
                    let test = unsafe { borrow_node(fd_ptr(x, FD_SL_TESTEXPR)) };
                    sublinks.push((is_any, sub, test));
                    visit_node(test, sublinks, joins)?;
                    return Ok(WalkCtrl::Skip);
                }
                if k == NK_JOIN {
                    joins.push(unsafe { borrow_node(x) });
                }
                if k == NK_QUERY {
                    return Ok(WalkCtrl::Skip);
                }
                Ok(WalkCtrl::Recurse)
            })?;
            Ok(())
        }
        walk_query(
            q.node(),
            QTW_IGNORE_JOINALIASES | QTW_IGNORE_RT_SUBQUERIES | QTW_IGNORE_CTE_SUBQUERIES,
            true,
            &mut |x| {
                visit_node(unsafe { borrow_node(x) }, &mut sublinks, &mut joins)?;
                Ok(WalkCtrl::Skip)
            },
        )?;
        Ok(QueryFilterItems { sublinks, joins })
    }
    fn setop_is_union(&self, setop: NodeOpt<'pg>) -> bool {
        client::fd_get(setop.cast(), FD_SET_COMBINE_OP) == PG_SET_COMBINE_UNION
    }
    fn var_nulling_has(&self, var: NodeOpt<'pg>, rti: u32) -> bool {
        p_bms_member(read::var_nulling(var.node()).cast(), rti as i32)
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
