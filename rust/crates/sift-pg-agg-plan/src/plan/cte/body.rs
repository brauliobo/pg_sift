//! Safe Rust adapter for `sift-plan-ir::cte_body_driver`, backed by
//! `pl_cte_leaf`, `pl_cte_tree`, and direct Rust calls (zero C body dispatcher).

#![cfg(feature = "host-pg")]

use crate::ile::bounds::Facts;
use crate::ile::jsonb;
use crate::pg::{NodeOpt, borrow_node, opt_abi, planner_node};
use crate::plan::bridge::pg_ast::{PgCteHost, pg_equal};
use crate::plan::consts::F_DATE_PL_INTERVAL;
use crate::plan::cte::engines::resolve_values_rtes_rs;
use crate::plan::cte::fold::fold_expression;
use crate::plan::cte::leaf::{
    F_DATE_TIMESTAMP, F_DATE_TIMESTAMPTZ, F_DATE_TRUNC_TEXT_TIMESTAMP, F_DATE_TRUNC_TEXT_TIMESTAMPTZ, F_TIMESTAMP_DATE,
    F_TIMESTAMPTZ_DATE, NK_ACOERCE, NK_AGGREF, NK_BOOL, NK_BOOLTEST, NK_CASE, NK_COALESCE, NK_CONST, NK_CVIO, NK_FSEL,
    NK_FUNC, NK_LIST, NK_NULLTEST, NK_OP, NK_RELABEL, NK_SAOP, NK_SUBREF, NK_TE, NK_VAR, PG_NTEST_IS_NOT_NULL,
    node_tags, p_bms_add, p_bms_free, p_list_free, pg_is_18_plus,
};
use crate::plan::cte::props::trunc_unit_year_or_finer_rs;
use crate::plan::cte::tree::{child_cols_read, planner_replaces, remap_reader_expr, strip_sublinks, unwrap_relabel};
use crate::plan::fields::{Child, child, list_node, required, set_fields, typed};
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::{cte, pg};
use core::ptr;
use sift_abi::PgNode;
use sift_abi::pg::{DATEOID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_sys::pg as sys;
use sift_plan_ir::cte::body_driver::{CalEndpointStep, CteBodyHost, EvalColStep};
use sift_plan_ir::cte::hoist_driver::run_body_only_hoist_where_raises;
use sift_plan_ir::cte::projection_driver::run_projects_after_join;
use sift_plan_ir::cte::props_driver::run_exists_same_srf;
use sift_plan_ir::cte::read_eval_driver::{run_col_evaluated_with_having, run_conds_on_folded, run_reader_conds};
use sift_plan_ir::pg_ast::PgAstRead;
use std::collections::BTreeSet;

impl<'pg> CteBodyHost for PgCteHost<'pg> {
    fn prepare_check_body(
        &mut self,
        owner: NodeOpt<'pg>,
        cte: NodeOpt<'pg>,
        ancestors: NodeOpt<'pg>,
    ) -> Result<(NodeOpt<'pg>, NodeOpt<'pg>), SiftError> {
        let cte = required::<sys::CommonTableExpr>(cte)?;
        let body = opt_abi(cte.ctequery());
        let resolved = resolve_values_rtes_rs(body, ancestors)?;
        let chk_body = if checks::jsonb_srf(resolved)? != 0 {
            let c = expressions::copy_node(resolved)?;
            let name = cte.ctename().node_opt().ok_or_else(|| SiftError::invariant("missing CTE name"))?;
            jsonb::strip_srfs(c, ancestors, owner, body, Some(name))?;
            c
        } else {
            resolved
        };
        let rest_node = expressions::copy_node(chk_body)?;
        let rest = required::<sys::Query>(rest_node)?;
        strip_sublinks(rest_node, false)?;
        super::fields::clear_clauses(rest);

        let cjt = child!(chk_body, Query, jointree);
        if rest.jointree().is_some() && cjt.is_some() {
            let fr = expressions::from_expr(child!(cjt, FromExpr, fromlist), Default::default())?.as_ptr();
            crate::plan::fields::write_fields!(rest, jointree = fr.cast());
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
            expressions::append(expressions::copy_list(parents)?, extra_parent)?
        } else {
            parents
        };
        let r = checks::body_raises(p_list, q, expr, safe_queries, u64::from(skip_aggs))? != 0;
        if extra_parent.is_some() {
            p_list_free(p_list.as_ptr());
        }
        Ok(r)
    }

    fn clear_arm_quals(&mut self, arm: NodeOpt<'pg>) -> Result<(), SiftError> {
        let jt = child!(arm, Query, jointree);
        let fr = expressions::from_expr(child!(jt, FromExpr, fromlist), Default::default())?.as_ptr();
        set_fields!(arm.as_ptr(), Query, jointree = fr.cast());
        Ok(())
    }

    fn folds_safe_inputs(&mut self, body: NodeOpt<'pg>, expr: NodeOpt<'pg>) -> Result<bool, SiftError> {
        if let Some(agg) = typed::<sys::Aggref>(expr)
            && agg.agglevelsup() == 0
        {
            let l3 = crate::plan::bridge::pg_ast::pg_list_from([
                list_node(agg.aggdirectargs()),
                list_node(agg.args()),
                opt_abi(agg.aggfilter()),
            ])?;
            let raises = checks::query_expr_raises(body, l3)? != 0;
            p_list_free(l3.as_ptr());
            return Ok(!raises);
        }
        Ok(false)
    }

    fn tle_info(&self, te: NodeOpt<'pg>) -> (i16, bool, u32, NodeOpt<'pg>) {
        let Some(te) = typed::<sys::TargetEntry>(te) else { return Default::default() };
        (te.resno(), te.resjunk(), te.ressortgroupref(), opt_abi(te.expr()))
    }

    fn tle_by_resno(&self, tlist: NodeOpt<'pg>, resno: i16) -> (bool, bool, NodeOpt<'pg>) {
        let te = expressions::target_by_resno(tlist, resno as i64 as u64).ok().flatten();
        let Some(te) = typed::<sys::TargetEntry>(te) else { return Default::default() };
        (true, te.resjunk(), opt_abi(te.expr()))
    }

    fn pull_varnos(&mut self, expr: NodeOpt<'pg>) -> Result<BTreeSet<u32>, SiftError> {
        let bms_node = expressions::varnos(expr)?;

        Ok(self.bms_members(bms_node).into_iter().collect())
    }

    fn and_clauses(&mut self, quals: NodeOpt<'pg>) -> Result<Vec<NodeOpt<'pg>>, SiftError> {
        Ok(expressions::implicit_ands(quals)?.iter().collect())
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
        let isnull = read::const_isnull(crate::pg::tagged(n).and_then(|node| node.cast())) != 0;
        let is_i8 = read::const_type(crate::pg::tagged(n).and_then(|node| node.cast())) as u32 == INT8OID;
        let val = if !isnull && is_i8 {
            read::const_value(crate::pg::tagged(n).and_then(|node| node.cast())) as i64
        } else {
            0
        };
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
        let cols = take_members(self, members, |member| member as i32);
        Ok((all, cols))
    }

    fn eval_col_step(&self, n: NodeOpt<'pg>, need_agg: bool, rti: u32, col: i16) -> EvalColStep<NodeOpt<'pg>> {
        let p = n.as_ptr();
        let (_, k, _) = node_tags(p);
        let step = |action, next| EvalColStep { action, next };

        let first_arg = |arg| {
            let args = super::leaf::node_list(arg);
            step(if args.is_empty() { 0 } else { 2 }, args.get(0))
        };
        match k {
            NK_AGGREF => match typed::<sys::Aggref>(n) {
                Some(agg) if agg.agglevelsup() == 0 && agg.aggfilter().is_none() => step(4, list_node(agg.args())),
                _ => step(0, None),
            },
            NK_LIST => step(3, n),
            NK_OP => step(
                2,
                crate::pg::tagged(n).and_then(|n| n.operator()).map(|(_, op)| op).and_then(|v| list_node(v.args())),
            ),
            NK_FUNC => step(2, child!(n, FuncExpr, args)),
            NK_RELABEL => step(2, child!(n, RelabelType, arg)),
            NK_CVIO => step(2, child!(n, CoerceViaIO, arg)),
            NK_BOOL => first_arg(child!(n, BoolExpr, args)),
            NK_COALESCE => first_arg(child!(n, CoalesceExpr, args)),
            _ if need_agg => step(0, None),
            NK_VAR => {
                let hit =
                    read::var_no(p) as u32 == rti && read::var_attno(p) as i16 == col && read::var_levelsup(p) == 0;
                step(u8::from(hit), None)
            }
            NK_TE => step(2, child!(n, TargetEntry, expr)),
            NK_CASE => {
                let next = child!(n, CaseExpr, arg).or_else(|| {
                    let first = super::leaf::node_list(child!(n, CaseExpr, args)).get(0)?;
                    child!(Some(first), CaseWhen, expr)
                });
                step(if next.is_some() { 2 } else { 0 }, next)
            }
            NK_SAOP => first_arg(child!(n, ScalarArrayOpExpr, args)),
            NK_ACOERCE => step(2, crate::plan::fields::arraycoerce_arg(n)),
            NK_NULLTEST => step(2, child!(n, NullTest, arg)),
            NK_BOOLTEST => step(2, child!(n, BooleanTest, arg)),
            NK_FSEL => step(2, child!(n, FieldSelect, arg)),
            NK_SUBREF => step(2, child!(n, SubscriptingRef, refexpr)),
            _ => step(0, None),
        }
    }

    fn cal_endpoint_step(&mut self, n: NodeOpt<'pg>) -> Result<CalEndpointStep<NodeOpt<'pg>>, SiftError> {
        let p = n.as_ptr();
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
            let args = super::leaf::node_list(
                crate::pg::tagged(n).and_then(|n| n.operator()).map(|(_, op)| op).and_then(|v| list_node(v.args())),
            );
            if expressions::operator_function(opno)? as u32 == F_DATE_PL_INTERVAL && args.len() == 2 {
                let a1 = args.get(1).as_ptr();
                if node_tags(a1).1 == NK_CONST && read::const_isnull(planner_node(&a1)) == 0 {
                    // SAFETY: the interval belongs to the query, which is live.
                    let interval = unsafe { PgRef::from_raw(a1.cast_const().cast()) };
                    if let Some(days) = Facts::NONE.interval_days(interval)? {
                        out.kind = 3;
                        (out.val, out.val2) = (days.low, days.high);
                        out.child = args.get(0);
                    }
                }
            }
        } else if k == NK_FUNC {
            let fid = read::func_id(planner_node(&p)) as u32;
            let args = super::leaf::node_list(child!(n, FuncExpr, args));
            if (fid == F_DATE_TRUNC_TEXT_TIMESTAMP || fid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ)
                && trunc_unit_year_or_finer_rs(args.get(0))?
            {
                out.kind = 4;
                out.val = if fid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ { 14 } else { 0 };
                out.child = args.get(1);
            } else if matches!(fid, F_DATE_TIMESTAMP | F_TIMESTAMP_DATE | F_DATE_TIMESTAMPTZ | F_TIMESTAMPTZ_DATE) {
                out.kind = 5;
                out.val = if fid == F_DATE_TIMESTAMPTZ || fid == F_TIMESTAMPTZ_DATE { 7 } else { 0 };
                out.child = args.get(0);
            }
        }
        Ok(out)
    }

    fn sub_qual_clause_info(&self, clause: NodeOpt<'pg>) -> (bool, bool, NodeOpt<'pg>) {
        let p = clause.as_ptr();
        let (_, k, _) = node_tags(p);
        if k == NK_CONST {
            let is_true = cte::is_true(crate::pg::planner_node(&p));
            return (is_true, false, None);
        }
        if let Some(test) = typed::<sys::NullTest>(clause)
            && test.nulltesttype().0 as u64 == PG_NTEST_IS_NOT_NULL
            && !test.argisrow()
        {
            return (false, true, unwrap_relabel(opt_abi(test.arg())));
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
            for rte in super::leaf::node_list(child!(chk, Query, rtable)).iter() {
                let ge = crate::plan::fields::group_expressions(rte);
                if ge.is_some() && checks::query_expr_raises(no_quals, ge)? != 0 {
                    lists.push(ge);
                }
            }
            Ok((false, lists))
        } else {
            let query = required::<sys::Query>(chk)?;
            let tl = list_node(query.target_list());
            let mut groups = None;
            for sgc in super::leaf::node_list(list_node(query.group_clause())).iter() {
                groups = expressions::append(groups, expressions::sort_expression(sgc, tl)?)?;
            }
            if groups.is_some() && checks::query_expr_raises(no_quals, groups)? != 0 {
                lists.push(groups);
            } else if groups.is_some() {
                p_list_free(groups.as_ptr());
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
        let groups = super::leaf::node_list(groups);
        let strip = |expr| {
            super::tree::mutate(expr, None, |node| {
                for group in groups.iter() {
                    if pg_equal(node, group)? {
                        return Ok(Some(checks::quiet_param(node)?));
                    }
                }
                Ok(None)
            })
        };
        let query = required::<sys::Query>(chk)?;
        set_fields!(
            chk.as_ptr(),
            Query,
            targetList = strip(list_node(query.target_list()))?.as_ptr().cast(),
            havingQual = strip(opt_abi(query.having_qual()))?.as_ptr().cast(),
        );
        Ok(())
    }
    fn query_limits(&self, q: NodeOpt<'pg>) -> (NodeOpt<'pg>, NodeOpt<'pg>) {
        let query = typed::<sys::Query>(q);
        (opt_abi(query.and_then(|v| v.limit_count())), opt_abi(query.and_then(|v| v.limit_offset())))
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
        planner_replaces(n.as_ptr().cast())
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
        run_col_evaluated_with_having(self, q, child!(q, Query, having_qual), rti, col, all, used)
    }
    fn sgc_expr(&mut self, sgc: NodeOpt<'pg>, tlist: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
        Ok(expressions::sort_expression(sgc, tlist)?)
    }
}
pub(crate) fn take_members<'pg, C: FromIterator<T>, T>(
    host: &impl PgAstRead<Node = sift_pg_base::pg::borrow::PgRef<'pg, PgNode>>,
    members: NodeOpt<'pg>,
    convert: impl Fn(u32) -> T,
) -> C {
    let taken = host.bms_members(members).into_iter().map(convert).collect();
    p_bms_free(members.as_ptr());
    taken
}

use sift_pg_base::pg::borrow::PgRefOpt;
