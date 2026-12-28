//! Safe Rust adapter for `sift-plan-ir::cte_body_driver`, backed by
//! `pl_cte_leaf`, `pl_cte_tree`, and direct Rust calls (zero C body dispatcher).

#![cfg(feature = "host-pg")]

use crate::ile::jsonb;
use crate::plan::bridge::ir::pg_ptr;
use crate::plan::cte::leaf::fd_ptr;
use crate::plan::cte::leaf::fd_set_ptr;
use crate::plan::host::client;
use crate::plan::host::cte;
use crate::plan::host::cte::expressions;
use crate::plan::host::pg;
use crate::plan::host::scope::shape::checks;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use std::collections::BTreeSet;

use sift_abi::pg::{DATEOID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_host::SiftError;
use sift_plan_ir::cte::body_driver::CalEndpointStep;
use sift_plan_ir::cte::body_driver::CteBodyHost;
use sift_plan_ir::cte::body_driver::EvalColStep;
use sift_plan_ir::cte::fold_driver::run_fold_consts;
use sift_plan_ir::cte::hoist_driver::run_body_only_hoist_where_raises;
use sift_plan_ir::cte::projection_driver::run_projects_after_join;
use sift_plan_ir::cte::props_driver::run_exists_same_srf;
use sift_plan_ir::cte::read_eval_driver::run_col_evaluated_with_having;
use sift_plan_ir::cte::read_eval_driver::run_conds_on_folded;
use sift_plan_ir::cte::read_eval_driver::run_cte_inlined;
use sift_plan_ir::cte::read_eval_driver::run_cte_union_all;
use sift_plan_ir::cte::read_eval_driver::run_reader_conds;
use sift_plan_ir::pg_ast::{PgAstRead, PgPtr};

use crate::plan::bridge::pg_ast::PgCteHost;
use crate::plan::bridge::pg_ast::pg_equal;
use crate::plan::consts::F_DATE_PL_INTERVAL;
use crate::plan::cte::engines::resolve_values_rtes_rs;
use crate::plan::cte::leaf::{
    F_DATE_TIMESTAMP, F_DATE_TIMESTAMPTZ, F_DATE_TRUNC_TEXT_TIMESTAMP,
    F_DATE_TRUNC_TEXT_TIMESTAMPTZ, F_TIMESTAMP_DATE, F_TIMESTAMPTZ_DATE, FD_ACOERCE_ARG,
    FD_AGG_DIRECTARGS, FD_AGG_FILTER, FD_AGG_LVLSUP, FD_BOOL_ARGS, FD_BTEST_ARG, FD_CASE_ARG,
    FD_CASE_ARGS, FD_CASEW_EXPR, FD_COALESCE_ARGS, FD_CTE_NAME, FD_CTE_QUERY, FD_CVIO_ARG,
    FD_FROM_LIST, FD_FSEL_ARG, FD_NTEST_ARG, FD_NTEST_ISROW, FD_NTEST_TYPE, FD_Q_DCLAUSE,
    FD_Q_GCLAUSE, FD_Q_HAVING, FD_Q_JOINTREE, FD_Q_LIMIT_CNT, FD_Q_LIMIT_OFF, FD_Q_SCLAUSE,
    FD_Q_TLIST, FD_Q_WCLAUSE, FD_RELABEL_ARG, FD_RTE_GROUPEXPRS, FD_SCALAR_ARR_ARGS,
    FD_SUBREF_EXPR, FD_TE_SGREF, NK_ACOERCE, NK_AGGREF, NK_BOOL, NK_BOOLTEST, NK_CASE, NK_COALESCE,
    NK_CONST, NK_CVIO, NK_FSEL, NK_FUNC, NK_LIST, NK_NULLTEST, NK_OP, NK_RELABEL, NK_SAOP,
    NK_SUBREF, NK_TE, NK_VAR, PG_NTEST_IS_NOT_NULL, fd_get, fd_set, node_tags, p_bms_add,
    p_bms_free, p_lappend, p_list_free, p_list_len, p_list_make3, p_list_nth, p_list_vec,
    pg_is_18_plus,
};
use crate::plan::cte::props::trunc_unit_year_or_finer_rs;
use crate::plan::cte::tree::{
    child_cols_read, mutate_expr, planner_replaces, remap_reader_expr, strip_sublinks,
    unwrap_relabel,
};
use crate::plan::host::client::read;

impl CteBodyHost for PgCteHost {
    fn prepare_check_body(
        &mut self,
        owner: PgPtr,
        cte: PgPtr,
        ancestors: PgPtr,
    ) -> Result<(PgPtr, PgPtr), SiftError> {
        let body = client::fd_ptr(cte.raw.cast(), FD_CTE_QUERY);
        let resolved = resolve_values_rtes_rs(body, ancestors.raw.cast())?;
        let chk_body = if checks::jsonb_srf(resolved.cast())? != 0 {
            let c = expressions::copy_node(PgPtr::new(resolved))?.raw;
            let name = client::fd_ptr(cte.raw.cast(), FD_CTE_NAME);
            jsonb::strip_srfs(c.cast(), ancestors.raw.cast(), owner.raw.cast(), body, name)?;
            c
        } else {
            resolved
        };
        let rest = expressions::copy_node(PgPtr::new(chk_body))?.raw;
        strip_sublinks(rest.cast(), false)?;
        for &f in &[
            FD_Q_TLIST,
            FD_Q_WCLAUSE,
            FD_Q_GCLAUSE,
            FD_Q_DCLAUSE,
            FD_Q_SCLAUSE,
            FD_Q_HAVING,
        ] {
            fd_set(rest, f, 0)?;
        }
        let cjt = fd_ptr(chk_body, FD_Q_JOINTREE);
        if !fd_ptr(rest, FD_Q_JOINTREE).is_null() && !cjt.is_null() {
            let fr = expressions::from_expr(
                PgPtr::new(fd_ptr(cjt, FD_FROM_LIST).cast::<PgNode>()),
                Default::default(),
            )?
            .raw
            .cast::<c_void>();
            fd_set_ptr(rest, FD_Q_JOINTREE, fr)?;
        }
        Ok((PgPtr::new(chk_body), PgPtr::new(rest)))
    }

    fn cte_union_all(&mut self, setops: PgPtr) -> Result<bool, SiftError> {
        run_cte_union_all(self, setops)
    }

    fn body_expr_may_raise_stack(
        &mut self,
        parents: PgPtr,
        extra_parent: PgPtr,
        q: PgPtr,
        expr: PgPtr,
        safe_queries: PgPtr,
        skip_aggs: bool,
    ) -> Result<bool, SiftError> {
        let p_list = if !extra_parent.is_null() {
            let cp = expressions::copy_list(parents)?.raw.cast::<c_void>();
            p_lappend((cp) as usize as u64, (extra_parent.raw) as usize as u64)? as usize
                as *mut PgNode
        } else {
            parents.raw
        };
        let r = checks::body_raises(
            PgPtr::new(p_list),
            q,
            expr,
            safe_queries,
            u64::from(skip_aggs),
        )? != 0;
        if !extra_parent.is_null() {
            p_list_free(p_list.cast());
        }
        Ok(r)
    }

    fn clear_arm_quals(&mut self, arm: PgPtr) -> Result<(), SiftError> {
        let jt = client::fd_ptr(arm.raw.cast(), FD_Q_JOINTREE);
        let fr = expressions::from_expr(
            PgPtr::new(fd_ptr(jt, FD_FROM_LIST).cast::<PgNode>()),
            Default::default(),
        )?
        .raw
        .cast::<c_void>();
        client::fd_set_ptr(arm.raw.cast(), FD_Q_JOINTREE, fr);
        Ok(())
    }

    fn query_sorts_raise(&mut self, q: PgPtr) -> Result<bool, SiftError> {
        Ok(checks::sorts_raise(q)? != 0)
    }

    fn projects_after_join(
        &mut self,
        top: PgPtr,
        owner: PgPtr,
        cte: PgPtr,
        resno: i16,
    ) -> Result<bool, SiftError> {
        run_projects_after_join(self, top, owner, cte, resno)
    }

    fn folds_safe_inputs(&mut self, body: PgPtr, expr: PgPtr) -> Result<bool, SiftError> {
        if client::node_tags(expr.raw.cast(), false).1 == NK_AGGREF
            && client::fd_get(expr.raw.cast(), FD_AGG_LVLSUP) == 0
        {
            let l3 = p_list_make3(
                client::fd_ptr(expr.raw.cast(), FD_AGG_DIRECTARGS),
                read::agg_args(expr.raw).cast(),
                client::fd_ptr(expr.raw.cast(), FD_AGG_FILTER),
            )? as usize as *mut PgNode;
            let raises = checks::query_expr_raises(body, PgPtr::new(l3))? != 0;
            p_list_free(l3.cast());
            return Ok(!raises);
        }
        Ok(false)
    }

    fn body_exact_bounded(
        &mut self,
        top: PgPtr,
        parents: PgPtr,
        cte: PgPtr,
    ) -> Result<bool, SiftError> {
        Ok(checks::exact_bounded(top.raw.cast(), parents.raw.cast(), cte.raw.cast())? != 0)
    }

    fn body_only_hoist_where_raises(
        &mut self,
        parents: PgPtr,
        ancestors: PgPtr,
        cte: PgPtr,
        safe_queries: PgPtr,
    ) -> Result<bool, SiftError> {
        run_body_only_hoist_where_raises(self, parents, ancestors, cte, safe_queries)
    }

    fn tle_info(&self, te: PgPtr) -> (i16, bool, u32, PgPtr) {
        let p = te.raw.cast::<c_void>();
        (
            read::tle_resno(p) as i16,
            read::tle_resjunk(p) != 0,
            fd_get(p, FD_TE_SGREF) as u32,
            PgPtr::new(read::tle_expr(p)),
        )
    }

    fn tle_by_resno(&self, tlist: PgPtr, resno: i16) -> (bool, bool, PgPtr) {
        let te = expressions::target_by_resno(tlist, resno as i64 as u64)
            .map(|p: PgPtr| p.raw.cast::<c_void>())
            .unwrap_or(ptr::null_mut());
        if te.is_null() {
            (false, false, PgPtr::default())
        } else {
            (
                true,
                read::tle_resjunk(te) != 0,
                PgPtr::new(read::tle_expr(te)),
            )
        }
    }

    fn contain_var_clause(&mut self, expr: PgPtr) -> Result<bool, SiftError> {
        Ok(expressions::has_vars(expr)? != 0)
    }

    fn pull_vars(&mut self, expr: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let lp = expressions::pull_vars(expr)?.raw.cast::<c_void>();
        Ok(p_list_vec(lp.cast()).into_iter().map(pg_ptr).collect())
    }

    fn pull_varnos(&mut self, expr: PgPtr) -> Result<BTreeSet<u32>, SiftError> {
        let bms = expressions::varnos(expr)?.raw;
        Ok(self.bms_members(PgPtr::new(bms)).into_iter().collect())
    }

    fn and_clauses(&mut self, quals: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let lp = expressions::implicit_ands(quals)?.raw.cast::<c_void>();
        Ok(p_list_vec(lp.cast()).into_iter().map(pg_ptr).collect())
    }

    fn exists_same_srf(
        &mut self,
        parents: PgPtr,
        body: PgPtr,
        clause: PgPtr,
        reader_varno: u32,
        fn_rte: PgPtr,
        depth: i32,
        tvars: &[u32],
        safe_queries: PgPtr,
    ) -> Result<bool, SiftError> {
        let mut bms = ptr::null_mut::<PgNode>();
        for &v in tvars {
            bms = p_bms_add(bms, v as i32)? as usize as *mut PgNode;
        }
        let ok = run_exists_same_srf(
            self,
            parents,
            body,
            clause,
            reader_varno,
            fn_rte,
            depth,
            PgPtr::new(bms),
            safe_queries,
        )?;
        p_bms_free(bms.cast());
        Ok(ok)
    }

    fn cte_inlined(&mut self, cte: PgPtr) -> Result<bool, SiftError> {
        run_cte_inlined(self, cte)
    }

    fn fold_spine_expr(&mut self, expr: PgPtr) -> Result<Option<PgPtr>, SiftError> {
        let (ok, res) = run_fold_consts(self, expr, 2, 0)?;
        Ok(ok.then_some(res))
    }

    fn query_limits(&self, q: PgPtr) -> (PgPtr, PgPtr) {
        (
            super::leaf::child(q, FD_Q_LIMIT_CNT),
            super::leaf::child(q, FD_Q_LIMIT_OFF),
        )
    }

    fn limit_raises(&mut self, expr: PgPtr) -> Result<bool, SiftError> {
        Ok(checks::limit_raises(expr)? != 0)
    }

    fn const_int8_info(&self, n: PgPtr) -> (bool, bool, i64) {
        let isnull = read::const_isnull(n.raw) != 0;
        let is_i8 = read::const_type(n.raw) as u32 == INT8OID;
        let val = if !isnull && is_i8 {
            read::const_value(n.raw) as i64
        } else {
            0
        };
        (isnull, is_i8, val)
    }

    fn reader_conds(&mut self, q: PgPtr) -> Result<PgPtr, SiftError> {
        run_reader_conds(self, q)
    }

    fn cols_read(
        &mut self,
        q: PgPtr,
        rti: u32,
        all: bool,
        used: PgPtr,
    ) -> Result<(bool, BTreeSet<i32>), SiftError> {
        let (members, all) = child_cols_read(
            q.raw.cast(),
            rti,
            all,
            used.raw.cast(),
            ptr::null_mut(),
            false,
        )?;
        let cols = take_members(self, members, |member| member as i32);
        Ok((all, cols))
    }

    fn planner_replaces(&mut self, n: PgPtr) -> Result<bool, SiftError> {
        planner_replaces(n.raw.cast())
    }

    fn conds_on_folded(
        &mut self,
        conds: PgPtr,
        rti: u32,
        folded: PgPtr,
    ) -> Result<bool, SiftError> {
        run_conds_on_folded(self, conds, rti, folded)
    }

    fn col_evaluated(
        &mut self,
        q: PgPtr,
        rti: u32,
        col: i16,
        all: bool,
        used: PgPtr,
    ) -> Result<bool, SiftError> {
        run_col_evaluated_with_having(
            self,
            q,
            super::leaf::child(q, FD_Q_HAVING),
            rti,
            col,
            all,
            used,
        )
    }

    fn sgc_expr(&mut self, sgc: PgPtr, tlist: PgPtr) -> Result<PgPtr, SiftError> {
        Ok(expressions::sort_expression(sgc, tlist)?)
    }

    fn eval_col_step(&self, n: PgPtr, need_agg: bool, rti: u32, col: i16) -> EvalColStep {
        let p = n.raw.cast::<c_void>();
        let (_, k, _) = node_tags(p.cast());
        let step = |action: u8, next: *mut PgNode| EvalColStep {
            action,
            next: PgPtr::new(next),
        };
        let first_arg = |field: u16| {
            let args = fd_ptr(p, field);
            if args.is_null() {
                step(0, ptr::null_mut::<PgNode>())
            } else {
                step(2, p_list_nth(args, 0))
            }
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
                let hit = read::var_no(p) as u32 == rti
                    && read::var_attno(p) as i16 == col
                    && read::var_levelsup(p) == 0;
                step(u8::from(hit), ptr::null_mut::<PgNode>())
            }
            NK_TE => step(2, read::tle_expr(p)),
            NK_CASE => {
                let arg = fd_ptr(p, FD_CASE_ARG);
                let nxt = if !arg.is_null() {
                    arg
                } else {
                    let args = fd_ptr(p, FD_CASE_ARGS);
                    if !args.is_null() {
                        fd_ptr(p_list_nth(args, 0), FD_CASEW_EXPR)
                    } else {
                        ptr::null_mut::<sift_abi::PgNode>().cast()
                    }
                };
                if !nxt.is_null() {
                    step(2, nxt.cast::<PgNode>())
                } else {
                    step(0, ptr::null_mut::<PgNode>())
                }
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

    fn cal_endpoint_step(&mut self, n: PgPtr) -> Result<CalEndpointStep, SiftError> {
        let p = n.raw.cast::<c_void>();
        let (_, k, _) = node_tags(p.cast());
        let mut out = CalEndpointStep::default();
        if k == NK_CONST {
            let ci = pg::constant_value(p.cast(), 0)?;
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
            let args = read::op_args(p).cast::<c_void>();
            if expressions::operator_function(opno)? as u32 == F_DATE_PL_INTERVAL
                && p_list_len(args.cast()) == 2
            {
                let a1 = p_list_nth(args.cast(), 1).cast::<c_void>();
                if node_tags(a1.cast()).1 == NK_CONST && read::const_isnull(a1) == 0 {
                    let b = pg::interval_bounds(a1.cast())?;
                    if b.ok != 0 {
                        out.kind = 3;
                        out.val = b.lo;
                        out.val2 = b.hi;
                        out.child = PgPtr::new(p_list_nth(args.cast(), 0));
                    }
                }
            }
        } else if k == NK_FUNC {
            let fid = read::func_id(p) as u32;
            let args = read::func_args(p).cast::<c_void>();
            if (fid == F_DATE_TRUNC_TEXT_TIMESTAMP || fid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ)
                && trunc_unit_year_or_finer_rs(p_list_nth(args.cast(), 0).cast())?
            {
                out.kind = 4;
                out.val = if fid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ {
                    14
                } else {
                    0
                };
                out.child = PgPtr::new(p_list_nth(args.cast(), 1));
            } else if matches!(
                fid,
                F_DATE_TIMESTAMP | F_TIMESTAMP_DATE | F_DATE_TIMESTAMPTZ | F_TIMESTAMPTZ_DATE
            ) {
                out.kind = 5;
                out.val = if fid == F_DATE_TIMESTAMPTZ || fid == F_TIMESTAMPTZ_DATE {
                    7
                } else {
                    0
                };
                out.child = PgPtr::new(p_list_nth(args.cast(), 0));
            }
        }
        Ok(out)
    }

    fn sub_qual_clause_info(&self, clause: PgPtr) -> (bool, bool, PgPtr) {
        let p = clause.raw.cast::<c_void>();
        let (_, k, _) = node_tags(p.cast());
        if k == NK_CONST {
            let is_true = cte::is_true(p.cast());
            return (is_true, false, PgPtr::default());
        }
        if k == NK_NULLTEST
            && fd_get(p, FD_NTEST_TYPE) == PG_NTEST_IS_NOT_NULL
            && fd_get(p, FD_NTEST_ISROW) == 0
        {
            let arg = unwrap_relabel(fd_ptr(p, FD_NTEST_ARG));
            return (false, true, PgPtr::new(arg));
        }
        (false, false, PgPtr::default())
    }

    fn groups_raise_lists(
        &mut self,
        chk: PgPtr,
        no_quals: PgPtr,
    ) -> Result<(bool, Vec<PgPtr>), SiftError> {
        let mut lists = Vec::new();
        if pg_is_18_plus() {
            for &rte in crate::plan::cte::leaf::p_list_slice(
                read::query_rtable(chk.raw).cast::<c_void>().cast(),
            ) {
                let ge = fd_ptr(rte as usize as *mut sift_abi::PgNode, FD_RTE_GROUPEXPRS)
                    .cast::<PgNode>();
                if !ge.is_null() && checks::query_expr_raises(no_quals, PgPtr::new(ge))? != 0 {
                    lists.push(PgPtr::new(ge));
                }
            }
            Ok((false, lists))
        } else {
            let gc = client::fd_ptr(chk.raw.cast(), FD_Q_GCLAUSE);
            if !gc.is_null() {
                let tl = read::query_target_list(chk.raw).cast::<PgNode>();
                let mut groups = ptr::null_mut::<PgNode>();
                for &sgc in crate::plan::cte::leaf::p_list_slice(gc) {
                    groups = p_lappend(
                        (groups) as usize as u64,
                        (expressions::sort_expression(pg_ptr(sgc), PgPtr::new(tl))?.raw) as usize
                            as u64,
                    )? as usize as *mut PgNode;
                }
                if !groups.is_null()
                    && checks::query_expr_raises(no_quals, PgPtr::new(groups))? != 0
                {
                    lists.push(PgPtr::new(groups));
                } else {
                    p_list_free(groups.cast());
                }
            }
            Ok((true, lists))
        }
    }

    fn group_expr_quiet_after_body(
        &mut self,
        q: PgPtr,
        key: PgPtr,
        body: PgPtr,
        rti: u32,
    ) -> Result<bool, SiftError> {
        if checks::query_qual_raises(q, key)? == 0 {
            return Ok(true);
        }
        if let Some(input) = remap_reader_expr(key.raw.cast(), body.raw.cast(), rti, 0, true)? {
            return Ok(checks::query_expr_raises(body, PgPtr::new(input))? == 0);
        }
        Ok(false)
    }

    fn strip_pg17_quiet_groups(&mut self, chk: PgPtr, groups: PgPtr) -> Result<(), SiftError> {
        if pg_is_18_plus() {
            return Ok(());
        }
        let gvec = crate::plan::cte::leaf::p_list_slice(groups.raw.cast::<c_void>().cast());
        let strip = |node: *mut sift_abi::PgNode| -> Result<u64, SiftError> {
            mutate_expr(node, &mut |n| {
                for &g in gvec {
                    if pg_equal(pg_ptr(n), pg_ptr(g))? {
                        return Ok(Some(
                            (checks::quiet_param(n as usize as *mut sift_abi::PgNode)?) as usize
                                as u64,
                        ));
                    }
                }
                Ok(None)
            })
        };
        let tl = strip(read::query_target_list(chk.raw).cast::<c_void>().cast())?;
        client::fd_set(chk.raw.cast(), FD_Q_TLIST, tl);
        let hv =
            strip(client::fd_ptr(chk.raw.cast(), FD_Q_HAVING))? as usize as *mut sift_abi::PgNode;
        client::fd_set_ptr(chk.raw.cast(), FD_Q_HAVING, hv);
        Ok(())
    }
}
pub(crate) fn take_members<C: FromIterator<T>, T>(
    host: &impl PgAstRead,
    members: *mut PgNode,
    convert: impl Fn(u32) -> T,
) -> C {
    let taken = host
        .bms_members(PgPtr::new(members))
        .into_iter()
        .map(convert)
        .collect();
    p_bms_free(members.cast());
    taken
}
