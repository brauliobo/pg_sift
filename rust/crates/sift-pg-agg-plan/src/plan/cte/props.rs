#![cfg(feature = "host-pg")]
use super::leaf::node_list;
use crate::pg::{NodeOpt, opt_abi, planner_node};
use crate::plan::bridge::pg_ast::{PgCteHost, pg_contain_volatile, pg_equal};
use crate::plan::consts::{F_DATE_PL_INTERVAL, F_INTERVAL_PL_DATE};
use crate::plan::cte::engines::{resolve_values_rtes_rs, run_series_column_ref_rs, run_series_multi_ok_rs};
use crate::plan::cte::fold::fold_expression;
use crate::plan::cte::leaf::{
    F_DATE_MI_INTERVAL, F_DATE_TIMESTAMP, F_DATE_TIMESTAMPTZ, F_DATE_TRUNC_TEXT_TIMESTAMP,
    F_DATE_TRUNC_TEXT_TIMESTAMPTZ, F_GENERATE_SERIES_TIMESTAMP_TIMESTAMP_INTERVAL,
    F_GENERATE_SERIES_TIMESTAMPTZ_TIMESTAMPTZ_INTERVAL, F_TIMESTAMP_DATE, F_TIMESTAMPTZ_DATE, NK_AGGREF, NK_CONST,
    NK_FUNC, NK_GF, NK_NULLTEST, NK_OP, NK_PARAM, NK_PHV, NK_QUERY, NK_RELABEL, NK_SUBLINK, NK_VAR, NK_WINFUNC,
    PG_RTE_FUNCTION, PG_SL_EXISTS, cstr_string, node_tags, p_bms_empty, p_bms_free, p_list_free, p_list_len,
    p_list_nth,
};
use crate::plan::cte::left::run_quals_ec_safe_seen_rs;
use crate::plan::cte::tree::{
    WalkCtrl, fold_values_expr, mutate, no_sql_func, remap_reader_expr, series_subst_mutator, unwrap_relabel, walk_expr,
};
use crate::plan::fields::{child, list_node, set_fields, typed};
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::{client, pg};
use sift_abi::PgNode;
use sift_abi::pg::{INT4OID, INT8OID, INTERVALOID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_host::SiftError;
use sift_pg_sys::pg as sys;
use sift_plan_ir::cte::body_driver::run_calendar_endpoint;
use sift_plan_ir::cte::props_driver::{CtePropsHost, SeriesSafeStep, is_trunc_unit_year_or_finer};
use sift_plan_ir::cte::props_series::{CtePropsSeriesHost, DateTruncArg, SeriesConstInfo, SeriesFnArgs};

pub fn trunc_unit_year_or_finer_rs(n: NodeOpt<'_>) -> Result<bool, SiftError> {
    let n = n.as_ptr();
    if n.is_null() || node_tags(n).1 != NK_CONST {
        return Ok(false);
    }
    let ci = pg::constant_value(n, 1)?;
    if ci.is_null != 0 || ci.ty as u32 != TEXTOID || ci.value == 0 {
        return Ok(false);
    }
    // SAFETY: `ci.value` is a live NUL-terminated string allocated by `pg::constant_value`.
    let s = cstr_string(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(crate::pg::u64_const(ci.value)) });
    pg::free(ci.value as *mut _)?;
    Ok(is_trunc_unit_year_or_finer(&s))
}
impl<'pg> CtePropsSeriesHost for PgCteHost<'pg> {
    fn fold_gs_fn_args(&mut self, fexpr: NodeOpt<'pg>) -> Result<Option<SeriesFnArgs<NodeOpt<'pg>>>, SiftError> {
        let Some(fe) = self.fold_spine_expr(fexpr)? else { return Ok(None) };
        if fe.is_none() || client::node_tags(fe.as_ptr().cast(), false).1 != NK_FUNC {
            return Ok(None);
        }
        let fid = read::func_id(crate::pg::tagged(fe).and_then(|node| node.cast())) as u32;
        let info = pg::lookup_procedure(u64::from(fid))?;
        let gs = info.found != 0 && (info.flags & 8) != 0 && info.series != 0;
        let args = node_list(child!(fe, FuncExpr, args));
        let na = args.len();
        if !gs || (na != 2 && na != 3) {
            return Ok(None);
        }
        let Some(a0) = fold_values_expr(args.get(0))? else {
            return Ok(None);
        };
        let Some(a1) = fold_values_expr(args.get(1))? else {
            return Ok(None);
        };
        let a2 = if na == 3 {
            let Some(v) = fold_values_expr(args.get(2))? else {
                return Ok(None);
            };
            v
        } else {
            None
        };
        let fn_kind = if fid == F_GENERATE_SERIES_TIMESTAMP_TIMESTAMP_INTERVAL {
            1
        } else if fid == F_GENERATE_SERIES_TIMESTAMPTZ_TIMESTAMPTZ_INTERVAL {
            2
        } else {
            0
        };
        Ok(Some(SeriesFnArgs { fn_kind, lo: a0, hi: a1, step: a2 }))
    }
    fn const_series_info(&mut self, n: NodeOpt<'pg>) -> Result<SeriesConstInfo, SiftError> {
        let mut out = SeriesConstInfo::default();
        if n.is_none() || client::node_tags(n.as_ptr().cast(), false).1 != NK_CONST {
            return Ok(out);
        }
        let ci = pg::constant_value(n.as_ptr().cast(), 0)?;
        if ci.is_null != 0 {
            out.kind = 1;
            return Ok(out);
        }
        match ci.ty as u32 {
            INT4OID => {
                out.kind = 2;
                out.val = ci.value as i64;
            }
            INT8OID => {
                out.kind = 3;
                out.val = ci.value as i64;
            }
            TIMESTAMPOID | TIMESTAMPTZOID => {
                out.kind = if ci.ty as u32 == TIMESTAMPOID { 4 } else { 5 };
                out.val = ci.value as i64;
                out.finite = ci.finite != 0;
                out.ts_date = ci.date_or_sign as i32;
            }
            INTERVALOID => {
                out.kind = 6;
                out.finite = ci.finite != 0;
                out.iv_sign = ci.date_or_sign as i32;
                out.iv_month = (ci.months_days >> 32) as i32;
                out.iv_day = ci.months_days as i32;
                out.iv_time = ci.time as i64;
            }
            _ => out.kind = 7,
        }
        Ok(out)
    }
    fn make_series_const(&mut self, kind: u8, val: i64) -> Result<NodeOpt<'pg>, SiftError> {
        let (ty, is_i32) = match kind {
            2 => (INT4OID, true),
            3 => (INT8OID, false),
            4 => (TIMESTAMPOID, false),
            _ => (TIMESTAMPTZOID, false),
        };
        expressions::make_const(u64::from(ty), u64::from(is_i32), val as u64)
    }
    fn ts_pl_interval_safe(
        &mut self,
        is_tstz: bool,
        ts_const: NodeOpt<'pg>,
        step_const: NodeOpt<'pg>,
    ) -> Result<Option<i64>, SiftError> {
        let fl = 1u64 | if is_tstz { 0 } else { 2 };
        let o =
            pg::evaluate_step(fl, 1, ts_const.as_ptr().cast(), ts_const.as_ptr().cast(), step_const.as_ptr().cast())?;
        Ok((o.ok != 0).then_some(o.next as i64))
    }
    fn unwrap_date_trunc_arg(&mut self, n: NodeOpt<'pg>) -> Result<DateTruncArg<NodeOpt<'pg>>, SiftError> {
        let p = n.as_ptr().cast::<PgNode>();
        if p.is_null() || node_tags(p).1 != NK_FUNC {
            return Ok(DateTruncArg::default());
        }
        let fid = read::func_id(planner_node(&p)) as u32;
        let args = node_list(child!(n, FuncExpr, args));
        if (fid != F_DATE_TRUNC_TEXT_TIMESTAMP && fid != F_DATE_TRUNC_TEXT_TIMESTAMPTZ)
            || args.len() != 2
            || !trunc_unit_year_or_finer_rs(args.get(0))?
        {
            return Ok(DateTruncArg::default());
        }
        let a1 = args.get(1).as_ptr();
        if node_tags(a1).1 != NK_FUNC {
            return Ok(DateTruncArg::default());
        }
        let cfid = read::func_id(planner_node(&a1)) as u32;
        let cargs = read::func_args(planner_node(&a1)).cast::<PgNode>();
        if (cfid != F_TIMESTAMP_DATE && cfid != F_TIMESTAMPTZ_DATE) || p_list_len(cargs) != 1 {
            return Ok(DateTruncArg::default());
        }
        let dc = p_list_nth(cargs, 0).cast::<PgNode>();
        if node_tags(dc).1 != NK_CONST {
            return Ok(DateTruncArg::default());
        }
        let ci = pg::constant_value(dc, 0)?;
        if ci.is_null != 0 || ci.ty as u32 != sift_abi::pg::DATEOID || ci.finite == 0 {
            return Ok(DateTruncArg::default());
        }
        Ok(DateTruncArg {
            fn_kind: if fid == F_DATE_TRUNC_TEXT_TIMESTAMP { 1 } else { 2 },
            unit: args.get(0),
            date_adt: ci.value as i32,
        })
    }
    fn eval_date_trunc_step(
        &mut self,
        fn_kind: u8,
        unit: NodeOpt<'pg>,
        d1_adt: i32,
        d2_adt: i32,
        step_const: NodeOpt<'pg>,
    ) -> Result<(i64, i64, i64), SiftError> {
        let o = pg::timestamp_bounds(
            u64::from(fn_kind),
            unit.as_ptr().cast(),
            step_const.as_ptr().cast(),
            d1_adt as i64,
            d2_adt as i64,
        )?;
        Ok((o.lo as i64, o.hi as i64, o.next as i64))
    }
    fn calendar_endpoint(&mut self, n: NodeOpt<'pg>) -> Result<Option<(i64, i64)>, SiftError> {
        run_calendar_endpoint(self, n)
    }
}
impl<'pg> CtePropsHost for PgCteHost<'pg> {
    fn fold_spine_expr(&mut self, expr: NodeOpt<'pg>) -> Result<Option<NodeOpt<'pg>>, SiftError> {
        sift_plan_ir::cte::body_driver::CteBodyHost::fold_spine_expr(self, expr)
    }
    fn unwrap_series_tracked_col(&self, tlist: NodeOpt<'pg>, att: i16) -> NodeOpt<'pg> {
        let te = expressions::target_by_resno(tlist, att as i64 as u64).ok().flatten()?;
        if read::tle_resjunk(planner_node(&te.as_ptr().cast())) != 0 {
            return None;
        }
        let mut ex = child!(Some(te), TargetEntry, expr);
        for _ in 0..8 {
            match node_tags(ex?.as_ptr()).1 {
                NK_RELABEL => ex = child!(ex, RelabelType, arg),
                NK_FUNC => {
                    let args = node_list(child!(ex, FuncExpr, args));
                    let fid = read::func_id(crate::pg::tagged(ex).and_then(|node| node.cast())) as u32;
                    if args.len() != 1
                        || !matches!(fid, F_DATE_TIMESTAMPTZ | F_DATE_TIMESTAMP | F_TIMESTAMPTZ_DATE | F_TIMESTAMP_DATE)
                    {
                        break;
                    }
                    ex = args.get(0);
                }
                _ => break,
            }
        }
        ex
    }
    fn series_safe_step(&mut self, expr: NodeOpt<'pg>) -> Result<SeriesSafeStep<NodeOpt<'pg>>, SiftError> {
        let p = expr.as_ptr().cast::<PgNode>();
        let (_, k, _) = node_tags(p);
        let mut out = SeriesSafeStep::default();
        if k == NK_CONST {
            out.kind = 1;
        } else if k == NK_VAR {
            out.kind = 2;
        } else if k == NK_RELABEL {
            out.kind = 3;
            out.child = child!(expr, RelabelType, arg);
        } else if k == NK_FUNC || k == NK_OP {
            let fid = if k == NK_FUNC {
                read::func_id(planner_node(&p)) as u32
            } else {
                expressions::operator_function(read::op_no(p))? as u32
            };
            let args = node_list(if k == NK_FUNC {
                child!(expr, FuncExpr, args)
            } else {
                crate::pg::tagged(expr).and_then(|n| n.operator()).map(|(_, op)| op).and_then(|v| list_node(v.args()))
            });
            let na = args.len();
            if matches!(fid, F_DATE_TIMESTAMPTZ | F_DATE_TIMESTAMP | F_TIMESTAMPTZ_DATE | F_TIMESTAMP_DATE) && na == 1 {
                out.kind = 3;
                out.child = args.get(0);
            } else if matches!(fid, F_DATE_PL_INTERVAL | F_DATE_MI_INTERVAL | F_INTERVAL_PL_DATE) && na == 2 {
                let iv_first = fid == F_INTERVAL_PL_DATE;
                let iv = args.get(if iv_first { 0 } else { 1 }).as_ptr();
                if node_tags(iv).1 == NK_CONST && read::const_type(planner_node(&iv)) as u32 == INTERVALOID {
                    out.child = args.get(if iv_first { 1 } else { 0 });
                    out.kind = 4;
                    let ci = pg::constant_value(iv, 0)?;
                    out.iv_null = ci.is_null != 0;
                    if !out.iv_null {
                        out.iv_month = (ci.months_days >> 32) as i32;
                        out.iv_day = ci.months_days as i32;
                        out.iv_time = ci.time as i64;
                    }
                }
            }
        }
        Ok(out)
    }
    fn expr_const_free_quiet(&mut self, expr: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(expressions::has_vars(expr)? == 0
            && expressions::has_subplans(expr)? == 0
            && !pg_contain_volatile(expr)?
            && checks::may_raise(expr)? == 0)
    }
    fn exists_sublink_query(&self, c: NodeOpt<'pg>) -> NodeOpt<'pg> {
        let link = typed::<sys::SubLink>(c);
        if link.map_or(0, |v| v.sub_link_type().0 as u64) == PG_SL_EXISTS
            && !link.is_some_and(|v| v.testexpr().is_some())
        {
            child!(c, SubLink, subselect)
        } else {
            None
        }
    }
    fn quals_ec_safe_seen(
        &mut self,
        quals: NodeOpt<'pg>,
        flags: u8,
        seen: &mut Vec<NodeOpt<'pg>>,
    ) -> Result<bool, SiftError> {
        run_quals_ec_safe_seen_rs(quals, flags, seen)
    }
    fn and_clauses(&mut self, quals: NodeOpt<'pg>) -> Result<Vec<NodeOpt<'pg>>, SiftError> {
        Ok(expressions::implicit_ands(quals)?.iter().collect())
    }
    fn remap_seen_lhs_step(
        &mut self,
        prev: NodeOpt<'pg>,
        cur_rti: u32,
        sub_tlist: NodeOpt<'pg>,
        depth: i32,
    ) -> Result<Option<(NodeOpt<'pg>, bool)>, SiftError> {
        let mut ok = true;
        let mut other = false;
        let mapped = mutate(prev, None, |current| {
            let n = current.as_ptr();
            if !ok {
                return Ok(Some(None));
            }
            let (_, k, _) = node_tags(n);
            if k == NK_VAR {
                if read::var_levelsup(n) != 0 || read::var_no(n) as u32 != cur_rti {
                    let outer = expressions::copy_node(current)?;
                    set_fields!(outer.as_ptr(), Var, varlevelsup = (read::var_levelsup(outer.as_ptr()) + 1) as _);
                    other = true;
                    return Ok(Some(outer));
                }
                let att = read::var_attno(n) as i32;
                let te = if att > 0 { expressions::target_by_resno(sub_tlist, att as u64)? } else { None };
                if te.is_none() || read::tle_resjunk(crate::pg::tagged(te).and_then(|node| node.cast())) != 0 {
                    ok = false;
                    return Ok(Some(None));
                }
                let e = unwrap_relabel(child!(te, TargetEntry, expr));
                return Ok(Some(expressions::copy_node(e)?));
            }
            if matches!(k, NK_PARAM | NK_SUBLINK | NK_QUERY) {
                ok = false;
                return Ok(Some(None));
            }
            Ok(None)
        })?;
        if !ok || mapped.is_none() {
            return Ok(None);
        }
        let (fok, folded) = fold_expression(mapped, 2, depth)?;
        if !fok || expressions::vars_at_level(folded, 0)? == 0 {
            return Ok(None);
        }
        Ok(Some((unwrap_relabel(folded), other)))
    }
    fn match_srf_rte(
        &mut self,
        body: NodeOpt<'pg>,
        reader_varno: u32,
        fn_rte: NodeOpt<'pg>,
        depth: i32,
        er: NodeOpt<'pg>,
        er_depth: i32,
        tvars: NodeOpt<'pg>,
    ) -> Result<bool, SiftError> {
        let (Some(fr), Some(rr)) = (typed::<sys::RangeTblEntry>(fn_rte), typed::<sys::RangeTblEntry>(er)) else {
            return Ok(false);
        };
        if fr.rtekind().0 as u64 != PG_RTE_FUNCTION
            || rr.rtekind().0 as u64 != PG_RTE_FUNCTION
            || !fr.security_quals().is_empty()
            || !rr.security_quals().is_empty()
            || fr.funcordinality() != rr.funcordinality()
            || fr.functions().len() != 1
            || rr.functions().len() != 1
        {
            return Ok(false);
        }
        let rd = crate::plan::fields::required::<sys::RangeTblFunction>(opt_abi(fr.functions().get(0)))?;
        let er = crate::plan::fields::required::<sys::RangeTblFunction>(opt_abi(rr.functions().get(0)))?;
        if !rd.funcparams().is_empty()
            || !er.funcparams().is_empty()
            || rd.funccolcount() != er.funccolcount()
            || !pg_equal(list_node(rd.funccolnames()), list_node(er.funccolnames()))?
            || !pg_equal(list_node(rd.funccoltypes()), list_node(er.funccoltypes()))?
            || !pg_equal(list_node(rd.funccoltypmods()), list_node(er.funccoltypmods()))?
            || !pg_equal(list_node(rd.funccolcollations()), list_node(er.funccolcollations()))?
        {
            return Ok(false);
        }
        let Some(left) = rd.funcexpr().and_then(|e| e.cast::<sys::FuncExpr>()) else { return Ok(false) };
        let Some(right) = er.funcexpr().and_then(|e| e.cast::<sys::FuncExpr>()) else { return Ok(false) };
        if !no_sql_func(list_node(rr.functions()))?
            || !no_sql_func(list_node(fr.functions()))?
            || left.funcid() != right.funcid()
            || left.funcresulttype() != right.funcresulttype()
            || left.funccollid() != right.funccollid()
            || left.inputcollid() != right.inputcollid()
            || left.funcvariadic() != right.funcvariadic()
        {
            return Ok(false);
        }
        let Some(rem) = remap_reader_expr(list_node(left.args()), body, reader_varno, depth, false)? else {
            return Ok(false);
        };
        let Some(rem_f) = self.fold_spine_expr(rem)? else { return Ok(false) };
        let rvars_node = expressions::varnos(rem_f)?;
        let rvars = rvars_node.as_ptr();
        let args_match = expressions::bitmap_subset(rvars_node, tvars)? != 0;
        p_bms_free(rvars.cast());
        if !args_match {
            return Ok(false);
        }
        let original_args = list_node(right.args());
        let bad_ev = walk_expr(original_args.as_ptr(), true, &mut |n| {
            let (_, k, _) = node_tags(n);
            if k == NK_VAR {
                let bad = (read::var_levelsup(n) as i32) != er_depth
                    || (read::var_attno(n) as i32) <= 0
                    || !p_bms_empty(read::var_nulling(n).cast());
                return Ok(if bad { WalkCtrl::Stop } else { WalkCtrl::Skip });
            }
            if matches!(k, NK_PARAM | NK_SUBLINK | NK_QUERY | NK_AGGREF | NK_WINFUNC | NK_GF | NK_PHV) {
                return Ok(WalkCtrl::Stop);
            }
            Ok(WalkCtrl::Recurse)
        })?;
        if bad_ev {
            return Ok(false);
        }
        let er_args_node = expressions::copy_node(original_args)?;
        let er_args = er_args_node.as_ptr();
        pg::ast_increment_levels(er_args.cast::<PgNode>(), i64::from(-er_depth), i64::from(er_depth))?;
        let Some(er_f) = self.fold_spine_expr(er_args_node)? else { return Ok(false) };
        pg_equal(er_f, rem_f)
    }
    fn exists_body_quiet_without_srf(
        &mut self,
        parents_tf: NodeOpt<'pg>,
        body: NodeOpt<'pg>,
        sq: NodeOpt<'pg>,
        path_rtis: &[u32],
        safe_queries: NodeOpt<'pg>,
    ) -> Result<bool, SiftError> {
        let chk_sq_node = expressions::copy_node(sq)?;
        let chk_sq = chk_sq_node.as_ptr();
        let mut cq = chk_sq.cast::<PgNode>();
        for &rti in &path_rtis[..path_rtis.len().saturating_sub(1)] {
            let rte = p_list_nth(read::query_rtable(planner_node(&cq)).cast(), (rti as usize).saturating_sub(1))
                .cast::<PgNode>();
            cq = planner_node::<sys::RangeTblEntry>(&rte).and_then(|v| v.subquery()).as_ptr().cast::<PgNode>();
        }
        if let Some(&last_rti) = path_rtis.last() {
            let rte = p_list_nth(read::query_rtable(planner_node(&cq)).cast(), (last_rti as usize).saturating_sub(1))
                .cast::<PgNode>();
            set_fields!(rte, RangeTblEntry, functions = core::ptr::null_mut());
        }
        if pg_contain_volatile(chk_sq_node)? || checks::query_extern_param(chk_sq_node)? != 0 {
            return Ok(false);
        }
        let l1 = expressions::append(None, chk_sq_node)?;
        let raises = checks::body_raises(parents_tf, body, l1, safe_queries, 0)? != 0;
        p_list_free(l1.as_ptr());
        Ok(!raises)
    }
    fn rte_values_lists(&self, rte: NodeOpt<'pg>) -> NodeOpt<'pg> {
        child!(rte, RangeTblEntry, values_lists)
    }
    fn rtf_funcexpr(&self, rtf: NodeOpt<'pg>) -> NodeOpt<'pg> {
        child!(rtf, RangeTblFunction, funcexpr)
    }
    fn tle_expr(&self, te: NodeOpt<'pg>) -> NodeOpt<'pg> {
        child!(te, TargetEntry, expr)
    }
    fn resolve_values_rtes(&mut self, q: NodeOpt<'pg>, outer: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
        resolve_values_rtes_rs(q, outer)
    }
    fn subst_series_expr(
        &mut self,
        expr: NodeOpt<'pg>,
        varno: u32,
        keep_varno: u32,
        fn_varno: u32,
        fn_ptr: NodeOpt<'pg>,
        fn_val: NodeOpt<'pg>,
        row: NodeOpt<'pg>,
    ) -> Result<Option<NodeOpt<'pg>>, SiftError> {
        series_subst_mutator(expr, varno, keep_varno, fn_varno, fn_ptr, fn_val, row)
    }
    fn fold_values_expr(&mut self, expr: NodeOpt<'pg>) -> Result<Option<NodeOpt<'pg>>, SiftError> {
        fold_values_expr(expr)
    }
    fn contain_var_clause(&mut self, expr: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(expressions::has_vars(expr)? != 0)
    }
    fn series_column_ref(
        &mut self,
        rq: NodeOpt<'pg>,
        r1: u32,
        r2: u32,
        values_lists: NodeOpt<'pg>,
        tracked: NodeOpt<'pg>,
    ) -> Result<bool, SiftError> {
        run_series_column_ref_rs(rq, r1, r2, values_lists, tracked)
    }
    fn series_multi_ok(
        &mut self,
        rq: NodeOpt<'pg>,
        values_lists: NodeOpt<'pg>,
        r1: u32,
        r2: u32,
        rtf: NodeOpt<'pg>,
        tracked: NodeOpt<'pg>,
    ) -> Result<bool, SiftError> {
        run_series_multi_ok_rs(rq, values_lists, r1, r2, None, rtf, tracked)
    }
    fn qual_is_strict_or_nulltest(&mut self, qual: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(client::node_tags(qual.as_ptr().cast(), false).1 == NK_NULLTEST || checks::nonstrict(qual)? == 0)
    }
}

use sift_pg_base::pg::borrow::PgRefOpt;
