//! Safe Rust adapter for `sift-plan-ir::cte_body_driver`, backed by
//! `pl_cte_leaf`, `pl_cte_tree`, and direct Rust calls (zero C body dispatcher).

#![cfg(feature = "host-pg")]

use crate::ile::bounds::Facts;
use crate::ile::jsonb;
use crate::pg::NodeOpt;
use crate::pg::borrow_node;
use crate::plan::bridge::pg_ast::{NodePtr, PgCteHost, pg_equal};
use crate::plan::cte::leaf::{
    F_DATE_TIMESTAMP, F_DATE_TIMESTAMPTZ, F_DATE_TRUNC_TEXT_TIMESTAMP, F_DATE_TRUNC_TEXT_TIMESTAMPTZ, F_TIMESTAMP_DATE,
    F_TIMESTAMPTZ_DATE, FD_ACOERCE_ARG, FD_AGG_DIRECTARGS, FD_AGG_FILTER, FD_AGG_LVLSUP, FD_BOOL_ARGS, FD_BTEST_ARG,
    FD_CASE_ARG, FD_CASE_ARGS, FD_CASEW_EXPR, FD_COALESCE_ARGS, FD_CTE_NAME, FD_CTE_QUERY, FD_CVIO_ARG, FD_FROM_LIST,
    FD_FSEL_ARG, FD_NTEST_ARG, FD_NTEST_ISROW, FD_NTEST_TYPE, FD_Q_DCLAUSE, FD_Q_GCLAUSE, FD_Q_HAVING, FD_Q_JOINTREE,
    FD_Q_LIMIT_CNT, FD_Q_LIMIT_OFF, FD_Q_SCLAUSE, FD_Q_TLIST, FD_Q_WCLAUSE, FD_RELABEL_ARG, FD_RTE_GROUPEXPRS,
    FD_SCALAR_ARR_ARGS, FD_SUBREF_EXPR, FD_TE_SGREF, NK_ACOERCE, NK_AGGREF, NK_BOOL, NK_BOOLTEST, NK_CASE, NK_COALESCE,
    NK_CONST, NK_CVIO, NK_FSEL, NK_FUNC, NK_LIST, NK_NULLTEST, NK_OP, NK_RELABEL, NK_SAOP, NK_SUBREF, NK_TE, NK_VAR,
    PG_NTEST_IS_NOT_NULL, fd_get, fd_ptr, fd_set, fd_set_ptr, node_tags, p_bms_add, p_bms_free, p_lappend, p_list_free,
    p_list_len, p_list_nth, p_list_of, p_list_vec, pg_is_18_plus,
};
use crate::plan::host::cte::expressions;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::{client, cte, pg};
use core::ptr;
use sift_abi::PgNode;
use std::collections::BTreeSet;

use crate::plan::cte::fold::fold_expression;
use sift_abi::pg::{DATEOID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_plan_ir::cte::body_driver::{CalEndpointStep, CteBodyHost, EvalColStep};
use sift_plan_ir::cte::hoist_driver::run_body_only_hoist_where_raises;
use sift_plan_ir::cte::projection_driver::run_projects_after_join;
use sift_plan_ir::cte::props_driver::run_exists_same_srf;
use sift_plan_ir::cte::read_eval_driver::{run_col_evaluated_with_having, run_conds_on_folded, run_reader_conds};
use sift_plan_ir::pg_ast::PgAstRead;

use crate::plan::consts::F_DATE_PL_INTERVAL;
use crate::plan::cte::engines::resolve_values_rtes_rs;
use crate::plan::cte::props::trunc_unit_year_or_finer_rs;
use crate::plan::cte::tree::{
    child_cols_read, mutate_expr, planner_replaces, remap_reader_expr, strip_sublinks, unwrap_relabel,
};
use crate::plan::host::client::read;

impl<'pg> CteBodyHost for PgCteHost<'pg> {
    fn prepare_check_body(
        &mut self,
        owner: NodeOpt<'pg>,
        cte: NodeOpt<'pg>,
        ancestors: NodeOpt<'pg>,
    ) -> Result<(NodeOpt<'pg>, NodeOpt<'pg>), SiftError> {
        let body = super::leaf::child(cte, FD_CTE_QUERY);
        let resolved = resolve_values_rtes_rs(body, ancestors)?;
        let chk_body = if checks::jsonb_srf(resolved)? != 0 {
            let c = expressions::copy_node(resolved)?;
            let name = client::fd_ptr(cte.cast(), FD_CTE_NAME);
            jsonb::strip_srfs(c.cast(), ancestors.cast(), owner.cast(), body.node(), name)?;
            c
        } else {
            resolved
        };
        let rest_node = expressions::copy_node(chk_body)?;
        let rest = rest_node.node();
        strip_sublinks(rest_node, false)?;
        for &f in &[FD_Q_TLIST, FD_Q_WCLAUSE, FD_Q_GCLAUSE, FD_Q_DCLAUSE, FD_Q_SCLAUSE, FD_Q_HAVING] {
            fd_set(rest, f, 0);
        }
        let cjt = fd_ptr(chk_body.node(), FD_Q_JOINTREE);
        if !fd_ptr(rest, FD_Q_JOINTREE).is_null() && !cjt.is_null() {
            let fr =
                expressions::from_expr(unsafe { borrow_node(fd_ptr(cjt, FD_FROM_LIST)) }, Default::default())?.node();
            fd_set_ptr(rest, FD_Q_JOINTREE, fr);
        }
        Ok((chk_body, rest_node))
    }

    fn body_expr_may_raise_stack(
        &mut self,
        parents: NodeOpt<'pg>,
        extra_parent: NodeOpt<'pg>,
        q: NodeOpt<'pg>,
        expr: NodeOpt<'pg>,
        safe_queries: NodeOpt<'pg>,
        skip_aggs: bool,
    ) -> Result<bool, SiftError> {
        let p_list = if extra_parent.is_some() {
            let cp = expressions::copy_list(parents)?.node();
            p_lappend(cp, extra_parent.node())?
        } else {
            parents.node()
        };
        let r = checks::body_raises(unsafe { borrow_node(p_list) }, q, expr, safe_queries, u64::from(skip_aggs))? != 0;
        if extra_parent.is_some() {
            p_list_free(p_list);
        }
        Ok(r)
    }

    fn clear_arm_quals(&mut self, arm: NodeOpt<'pg>) -> Result<(), SiftError> {
        let jt = client::fd_ptr(arm.node(), FD_Q_JOINTREE);
        let fr = expressions::from_expr(unsafe { borrow_node(fd_ptr(jt, FD_FROM_LIST)) }, Default::default())?.node();
        client::fd_set_ptr(arm.node(), FD_Q_JOINTREE, fr);
        Ok(())
    }

    fn folds_safe_inputs(&mut self, body: NodeOpt<'pg>, expr: NodeOpt<'pg>) -> Result<bool, SiftError> {
        if client::node_tags(expr.node(), false).1 == NK_AGGREF && client::fd_get(expr.node(), FD_AGG_LVLSUP) == 0 {
            let l3 = p_list_of(&[
                crate::plan::cte::leaf::child(expr, FD_AGG_DIRECTARGS),
                unsafe { borrow_node(read::agg_args(expr.node())) },
                crate::plan::cte::leaf::child(expr, FD_AGG_FILTER),
            ])?;
            let raises = checks::query_expr_raises(body, unsafe { borrow_node(l3) })? != 0;
            p_list_free(l3);
            return Ok(!raises);
        }
        Ok(false)
    }

    fn tle_info(&self, te: NodeOpt<'pg>) -> (i16, bool, u32, NodeOpt<'pg>) {
        let p = te.node();
        (read::tle_resno(p) as i16, read::tle_resjunk(p) != 0, fd_get(p, FD_TE_SGREF) as u32, unsafe {
            borrow_node(read::tle_expr(p))
        })
    }

    fn tle_by_resno(&self, tlist: NodeOpt<'pg>, resno: i16) -> (bool, bool, NodeOpt<'pg>) {
        let te = expressions::target_by_resno(tlist, resno as i64 as u64)
            .map(|p: NodeOpt<'_>| p.node())
            .unwrap_or(ptr::null_mut());
        if te.is_null() {
            (false, false, None)
        } else {
            (true, read::tle_resjunk(te) != 0, unsafe { borrow_node(read::tle_expr(te)) })
        }
    }

    fn pull_varnos(&mut self, expr: NodeOpt<'pg>) -> Result<BTreeSet<u32>, SiftError> {
        let bms_node = expressions::varnos(expr)?;

        Ok(self.bms_members(bms_node).into_iter().collect())
    }

    fn and_clauses(&mut self, quals: NodeOpt<'pg>) -> Result<Vec<NodeOpt<'pg>>, SiftError> {
        Ok(p_list_vec(expressions::implicit_ands(quals)?))
    }

    fn exists_same_srf(
        &mut self,
        parents: NodeOpt<'pg>,
        body: NodeOpt<'pg>,
        clause: NodeOpt<'pg>,
        reader_varno: u32,
        fn_rte: NodeOpt<'pg>,
        depth: i32,
        tvars: &[u32],
        safe_queries: NodeOpt<'pg>,
    ) -> Result<bool, SiftError> {
        let mut bms = ptr::null_mut::<PgNode>();
        for &v in tvars {
            bms = p_bms_add(bms, v as i32)?;
        }
        let ok = run_exists_same_srf(
            self,
            parents,
            body,
            clause,
            reader_varno,
            fn_rte,
            depth,
            unsafe { borrow_node(bms) },
            safe_queries,
        )?;
        p_bms_free(bms);
        Ok(ok)
    }

    fn fold_spine_expr(&mut self, expr: NodeOpt<'pg>) -> Result<Option<NodeOpt<'pg>>, SiftError> {
        let (ok, res) = fold_expression(expr, 2, 0)?;
        Ok(ok.then_some(res))
    }

    fn const_int8_info(&self, n: NodeOpt<'pg>) -> (bool, bool, i64) {
        let isnull = read::const_isnull(n.node()) != 0;
        let is_i8 = read::const_type(n.node()) as u32 == INT8OID;
        let val = if !isnull && is_i8 { read::const_value(n.node()) as i64 } else { 0 };
        (isnull, is_i8, val)
    }

    fn cols_read(
        &mut self,
        q: NodeOpt<'pg>,
        rti: u32,
        all: bool,
        used: NodeOpt<'pg>,
    ) -> Result<(bool, BTreeSet<i32>), SiftError> {
        let (members, all) = child_cols_read(q, rti, all, used, None, false)?;
        let cols = take_members(self, unsafe { borrow_node(members) }, |member| member as i32);
        Ok((all, cols))
    }

    fn eval_col_step(&self, n: NodeOpt<'pg>, need_agg: bool, rti: u32, col: i16) -> EvalColStep<NodeOpt<'pg>> {
        let p = n.node();
        let (_, k, _) = node_tags(p);
        let step = |action: u8, next: *mut PgNode| EvalColStep { action, next: unsafe { borrow_node(next) } };
        let first_arg = |field: u16| {
            let args = fd_ptr(p, field);
            if args.is_null() { step(0, ptr::null_mut::<PgNode>()) } else { step(2, p_list_nth(args, 0)) }
        };
        match k {
            NK_AGGREF => {
                if fd_get(p, FD_AGG_LVLSUP) == 0 && fd_ptr(p, FD_AGG_FILTER).is_null() {
                    step(4, read::agg_args(p).cast::<PgNode>())
                } else {
                    step(0, ptr::null_mut::<PgNode>())
                }
            }
            NK_LIST => step(3, p.cast::<PgNode>()),
            NK_OP => step(2, read::op_args(p).cast::<PgNode>()),
            NK_FUNC => step(2, read::func_args(p).cast::<PgNode>()),
            NK_RELABEL => step(2, fd_ptr(p, FD_RELABEL_ARG).cast::<PgNode>()),
            NK_CVIO => step(2, fd_ptr(p, FD_CVIO_ARG).cast::<PgNode>()),
            NK_BOOL => first_arg(FD_BOOL_ARGS),
            NK_COALESCE => first_arg(FD_COALESCE_ARGS),
            _ if need_agg => step(0, ptr::null_mut::<PgNode>()),
            NK_VAR => {
                let hit =
                    read::var_no(p) as u32 == rti && read::var_attno(p) as i16 == col && read::var_levelsup(p) == 0;
                step(u8::from(hit), ptr::null_mut::<PgNode>())
            }
            NK_TE => step(2, read::tle_expr(p)),
            NK_CASE => {
                let arg = fd_ptr(p, FD_CASE_ARG);
                let nxt = if !arg.is_null() {
                    arg
                } else {
                    let args = fd_ptr(p, FD_CASE_ARGS);
                    if !args.is_null() { fd_ptr(p_list_nth(args, 0), FD_CASEW_EXPR) } else { ptr::null_mut() }
                };
                if !nxt.is_null() { step(2, nxt.cast::<PgNode>()) } else { step(0, ptr::null_mut::<PgNode>()) }
            }
            NK_SAOP => first_arg(FD_SCALAR_ARR_ARGS),
            NK_ACOERCE => step(2, fd_ptr(p, FD_ACOERCE_ARG).cast::<PgNode>()),
            NK_NULLTEST => step(2, fd_ptr(p, FD_NTEST_ARG).cast::<PgNode>()),
            NK_BOOLTEST => step(2, fd_ptr(p, FD_BTEST_ARG).cast::<PgNode>()),
            NK_FSEL => step(2, fd_ptr(p, FD_FSEL_ARG).cast::<PgNode>()),
            NK_SUBREF => step(2, fd_ptr(p, FD_SUBREF_EXPR).cast::<PgNode>()),
            _ => step(0, ptr::null_mut::<PgNode>()),
        }
    }

    fn cal_endpoint_step(&mut self, n: NodeOpt<'pg>) -> Result<CalEndpointStep<NodeOpt<'pg>>, SiftError> {
        let p = n.node();
        let (_, k, _) = node_tags(p);
        let mut out = CalEndpointStep::default();
        if k == NK_CONST {
            let ci = pg::constant_value(p, 0)?;
            if ci.is_null == 0 && ci.finite != 0 {
                let ty = ci.ty as u32;
                if ty == DATEOID {
                    out.kind = 1;
                    out.val = ci.value as i64;
                } else if ty == TIMESTAMPOID || ty == TIMESTAMPTZOID {
                    out.kind = 2;
                    out.val = ci.value as i64;
                }
            }
        } else if k == NK_OP {
            let opno = read::op_no(p);
            let args = read::op_args(p).cast::<PgNode>();
            if expressions::operator_function(opno)? as u32 == F_DATE_PL_INTERVAL && p_list_len(args) == 2 {
                let a1 = p_list_nth(args, 1);
                if node_tags(a1).1 == NK_CONST && read::const_isnull(a1) == 0 {
                    // SAFETY: the interval belongs to the query, which is live.
                    let interval = unsafe { PgRef::from_raw(a1.cast_const().cast()) };
                    if let Some(days) = Facts::NONE.interval_days(interval)? {
                        out.kind = 3;
                        (out.val, out.val2) = (days.low, days.high);
                        out.child = unsafe { borrow_node(p_list_nth(args, 0)) };
                    }
                }
            }
        } else if k == NK_FUNC {
            let fid = read::func_id(p) as u32;
            let args = read::func_args(p).cast::<PgNode>();
            if (fid == F_DATE_TRUNC_TEXT_TIMESTAMP || fid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ)
                && trunc_unit_year_or_finer_rs(unsafe { borrow_node(p_list_nth(args, 0)) })?
            {
                out.kind = 4;
                out.val = if fid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ { 14 } else { 0 };
                out.child = unsafe { borrow_node(p_list_nth(args, 1)) };
            } else if matches!(fid, F_DATE_TIMESTAMP | F_TIMESTAMP_DATE | F_DATE_TIMESTAMPTZ | F_TIMESTAMPTZ_DATE) {
                out.kind = 5;
                out.val = if fid == F_DATE_TIMESTAMPTZ || fid == F_TIMESTAMPTZ_DATE { 7 } else { 0 };
                out.child = unsafe { borrow_node(p_list_nth(args, 0)) };
            }
        }
        Ok(out)
    }

    fn sub_qual_clause_info(&self, clause: NodeOpt<'pg>) -> (bool, bool, NodeOpt<'pg>) {
        let p = clause.node();
        let (_, k, _) = node_tags(p);
        if k == NK_CONST {
            let is_true = cte::is_true(p);
            return (is_true, false, None);
        }
        if k == NK_NULLTEST && fd_get(p, FD_NTEST_TYPE) == PG_NTEST_IS_NOT_NULL && fd_get(p, FD_NTEST_ISROW) == 0 {
            let arg = unwrap_relabel(fd_ptr(p, FD_NTEST_ARG));
            return (false, true, unsafe { borrow_node(arg) });
        }
        (false, false, None)
    }

    fn groups_raise_lists(
        &mut self,
        chk: NodeOpt<'pg>,
        no_quals: NodeOpt<'pg>,
    ) -> Result<(bool, Vec<NodeOpt<'pg>>), SiftError> {
        let mut lists = Vec::new();
        if pg_is_18_plus() {
            for &rte in crate::plan::cte::leaf::p_list_slice(read::query_rtable(chk.node()).cast()) {
                let ge = fd_ptr(rte, FD_RTE_GROUPEXPRS);
                if !ge.is_null() && checks::query_expr_raises(no_quals, unsafe { borrow_node(ge) })? != 0 {
                    lists.push(unsafe { borrow_node(ge) });
                }
            }
            Ok((false, lists))
        } else {
            let gc = client::fd_ptr(chk.node(), FD_Q_GCLAUSE);
            if !gc.is_null() {
                let tl = read::query_target_list(chk.node()).cast::<PgNode>();
                let mut groups = ptr::null_mut::<PgNode>();
                for &sgc in crate::plan::cte::leaf::p_list_slice(gc) {
                    groups = p_lappend(
                        groups,
                        expressions::sort_expression(unsafe { borrow_node(sgc) }, unsafe { borrow_node(tl) })?.node(),
                    )?;
                }
                if !groups.is_null() && checks::query_expr_raises(no_quals, unsafe { borrow_node(groups) })? != 0 {
                    lists.push(unsafe { borrow_node(groups) });
                } else {
                    p_list_free(groups);
                }
            }
            Ok((true, lists))
        }
    }

    fn group_expr_quiet_after_body(
        &mut self,
        q: NodeOpt<'pg>,
        key: NodeOpt<'pg>,
        body: NodeOpt<'pg>,
        rti: u32,
    ) -> Result<bool, SiftError> {
        if checks::query_qual_raises(q, key)? == 0 {
            return Ok(true);
        }
        if let Some(input) = remap_reader_expr(key, body, rti, 0, true)? {
            return Ok(checks::query_expr_raises(body, input)? == 0);
        }
        Ok(false)
    }

    fn strip_pg17_quiet_groups(&mut self, chk: NodeOpt<'pg>, groups: NodeOpt<'pg>) -> Result<(), SiftError> {
        if pg_is_18_plus() {
            return Ok(());
        }
        let gvec = crate::plan::cte::leaf::p_list_slice(groups.node());
        let strip = |node: *mut PgNode| -> Result<*mut PgNode, SiftError> {
            mutate_expr(node, &mut |n| {
                for &g in gvec {
                    if pg_equal(unsafe { borrow_node(n) }, unsafe { borrow_node(g) })? {
                        return Ok(Some(checks::quiet_param(unsafe { borrow_node(n) })?));
                    }
                }
                Ok(None)
            })
        };
        let tl = strip(read::query_target_list(chk.node()).cast())?;
        client::fd_set_ptr(chk.node(), FD_Q_TLIST, tl);
        let hv = strip(client::fd_ptr(chk.node(), FD_Q_HAVING))?;
        client::fd_set_ptr(chk.node(), FD_Q_HAVING, hv);
        Ok(())
    }
    fn query_limits(&self, q: NodeOpt<'pg>) -> (NodeOpt<'pg>, NodeOpt<'pg>) {
        (super::leaf::child(q, FD_Q_LIMIT_CNT), super::leaf::child(q, FD_Q_LIMIT_OFF))
    }
    fn query_sorts_raise(&mut self, q: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(checks::sorts_raise(q)? != 0)
    }
    fn projects_after_join(
        &mut self,
        top: NodeOpt<'pg>,
        owner: NodeOpt<'pg>,
        cte: NodeOpt<'pg>,
        resno: i16,
    ) -> Result<bool, SiftError> {
        run_projects_after_join(self, top, owner, cte, resno)
    }
    fn body_exact_bounded(
        &mut self,
        top: NodeOpt<'pg>,
        parents: NodeOpt<'pg>,
        cte: NodeOpt<'pg>,
    ) -> Result<bool, SiftError> {
        Ok(checks::exact_bounded(top, parents, cte)? != 0)
    }
    fn body_only_hoist_where_raises(
        &mut self,
        parents: NodeOpt<'pg>,
        ancestors: NodeOpt<'pg>,
        cte: NodeOpt<'pg>,
        safe_queries: NodeOpt<'pg>,
    ) -> Result<bool, SiftError> {
        run_body_only_hoist_where_raises(self, parents, ancestors, cte, safe_queries)
    }
    fn contain_var_clause(&mut self, expr: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(expressions::has_vars(expr)? != 0)
    }
    fn limit_raises(&mut self, expr: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(checks::limit_raises(expr)? != 0)
    }
    fn reader_conds(&mut self, q: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
        run_reader_conds(self, q)
    }
    fn planner_replaces(&mut self, n: NodeOpt<'pg>) -> Result<bool, SiftError> {
        planner_replaces(n.cast())
    }
    fn conds_on_folded(&mut self, conds: NodeOpt<'pg>, rti: u32, folded: NodeOpt<'pg>) -> Result<bool, SiftError> {
        run_conds_on_folded(self, conds, rti, folded)
    }
    fn col_evaluated(
        &mut self,
        q: NodeOpt<'pg>,
        rti: u32,
        col: i16,
        all: bool,
        used: NodeOpt<'pg>,
    ) -> Result<bool, SiftError> {
        run_col_evaluated_with_having(self, q, super::leaf::child(q, FD_Q_HAVING), rti, col, all, used)
    }
    fn sgc_expr(&mut self, sgc: NodeOpt<'pg>, tlist: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
        Ok(expressions::sort_expression(sgc, tlist)?)
    }
}
pub(crate) fn take_members<'pg, C: FromIterator<T>, T>(
    host: &impl PgAstRead<Node = sift_pg_base::pg::borrow::PgRef<'pg, sift_abi::PgNode>>,
    members: NodeOpt<'pg>,
    convert: impl Fn(u32) -> T,
) -> C {
    let taken = host.bms_members(members).into_iter().map(convert).collect();
    p_bms_free(members.node());
    taken
}
