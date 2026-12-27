#![cfg(feature = "host-pg")]
use crate::plan::bridge::ir::pg_ptr;
use crate::plan::bridge::ir::ptr_u;
use crate::plan::bridge::pg_ast::pg_list_from;
use crate::plan::bridge::pg_ast::{PgCteHost, pg_contain_volatile, pg_equal};
use crate::plan::consts::{F_DATE_PL_INTERVAL, F_INTERVAL_PL_DATE};
use crate::plan::cte::engines::{
    resolve_values_rtes_rs, run_series_column_ref_rs, run_series_multi_ok_rs,
};
use crate::plan::cte::leaf::{
    F_DATE_MI_INTERVAL, F_DATE_TIMESTAMP, F_DATE_TIMESTAMPTZ, F_DATE_TRUNC_TEXT_TIMESTAMP,
    F_DATE_TRUNC_TEXT_TIMESTAMPTZ, F_GENERATE_SERIES_TIMESTAMP_TIMESTAMP_INTERVAL,
    F_GENERATE_SERIES_TIMESTAMPTZ_TIMESTAMPTZ_INTERVAL, F_TIMESTAMP_DATE, F_TIMESTAMPTZ_DATE,
    FD_FE_ARGS, FD_FE_COLLID, FD_FE_INCOLLID, FD_FE_RETTYPE, FD_FE_VARIADIC, FD_OPER_ARGS,
    FD_RELABEL_ARG, FD_RTE_FUNCORD, FD_RTE_FUNCS, FD_RTE_SEC_QUALS, FD_RTE_SUBQUERY, FD_RTE_VALUES,
    FD_RTF_COLCNT, FD_RTF_COLCOLLS, FD_RTF_COLNAMES, FD_RTF_COLTYPES, FD_RTF_COLTYPMODS,
    FD_RTF_EXPR, FD_RTF_PARAMS, FD_SL_SUBSELECT, FD_SL_TESTEXPR, FD_SL_TYPE, FD_VAR_LVLSUP,
    NK_AGGREF, NK_CONST, NK_FUNC, NK_GF, NK_NULLTEST, NK_OP, NK_PARAM, NK_PHV, NK_QUERY,
    NK_RELABEL, NK_SUBLINK, NK_VAR, NK_WINFUNC, PG_RTE_FUNCTION, PG_SL_EXISTS, cstr_u64, fd_get,
    fd_set, node_tags, p_bms_empty, p_bms_free, p_lappend, p_list_free, p_list_len, p_list_nth,
    p_list_vec,
};
use crate::plan::cte::left::run_quals_ec_safe_seen_rs;
use crate::plan::cte::tree::{
    WalkCtrl, fold_values_expr, make_int_const, mutate_expr, no_sql_func, remap_reader_expr,
    series_subst_mutator, unwrap_relabel, walk_expr,
};
use crate::plan::host::client;
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::pg;
use crate::plan::host::scope::shape::checks;
use sift_abi::pg::{INT4OID, INT8OID, INTERVALOID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_host::SiftError;
use sift_plan_ir::cte::body_driver::run_calendar_endpoint;
use sift_plan_ir::cte::fold_driver::run_fold_consts;
use sift_plan_ir::cte::props_driver::{CtePropsHost, SeriesSafeStep, is_trunc_unit_year_or_finer};
use sift_plan_ir::cte::props_series::{
    CtePropsSeriesHost, DateTruncArg, SeriesConstInfo, SeriesFnArgs,
};
use sift_plan_ir::pg_ast::PgPtr;
pub fn trunc_unit_year_or_finer_rs(n: u64) -> Result<bool, SiftError> {
    if n == 0 || node_tags(n).1 != NK_CONST {
        return Ok(false);
    }
    let ci = pg::constant_value(n as *mut _, 1)?;
    if ci.is_null != 0 || ci.ty as u32 != TEXTOID || ci.value == 0 {
        return Ok(false);
    }
    let s = cstr_u64(ci.value);
    pg::free(ci.value as *mut _)?;
    Ok(is_trunc_unit_year_or_finer(&s))
}
impl CtePropsSeriesHost for PgCteHost {
    fn fold_gs_fn_args(&mut self, fexpr: PgPtr) -> Result<Option<SeriesFnArgs>, SiftError> {
        let (ok, fe) = run_fold_consts(self, fexpr, 2, 0)?;
        if !ok || fe.is_null() || client::node_tags(fe.raw.cast(), false).1 != NK_FUNC {
            return Ok(None);
        }
        let fid = read::func_id(ptr_u(fe)) as u32;
        let info = pg::lookup_procedure(u64::from(fid))?;
        let gs = info.found != 0 && (info.flags & 8) != 0 && info.series != 0;
        let args = read::func_args(ptr_u(fe));
        let na = p_list_len(args);
        if !gs || (na != 2 && na != 3) {
            return Ok(None);
        }
        let Some(a0) = fold_values_expr(p_list_nth(args, 0))? else {
            return Ok(None);
        };
        let Some(a1) = fold_values_expr(p_list_nth(args, 1))? else {
            return Ok(None);
        };
        let a2 = if na == 3 {
            let Some(v) = fold_values_expr(p_list_nth(args, 2))? else {
                return Ok(None);
            };
            v
        } else {
            0
        };
        let fn_kind = if fid == F_GENERATE_SERIES_TIMESTAMP_TIMESTAMP_INTERVAL {
            1
        } else if fid == F_GENERATE_SERIES_TIMESTAMPTZ_TIMESTAMPTZ_INTERVAL {
            2
        } else {
            0
        };
        Ok(Some(SeriesFnArgs {
            fn_kind,
            lo: pg_ptr(a0),
            hi: pg_ptr(a1),
            step: pg_ptr(a2),
        }))
    }
    fn const_series_info(&mut self, n: PgPtr) -> Result<SeriesConstInfo, SiftError> {
        let mut out = SeriesConstInfo::default();
        if n.is_null() || client::node_tags(n.raw.cast(), false).1 != NK_CONST {
            return Ok(out);
        }
        let ci = pg::constant_value(n.raw.cast(), 0)?;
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
    fn make_series_const(&mut self, kind: u8, val: i64) -> Result<PgPtr, SiftError> {
        let (ty, is_i32) = match kind {
            2 => (INT4OID, true),
            3 => (INT8OID, false),
            4 => (TIMESTAMPOID, false),
            _ => (TIMESTAMPTZOID, false),
        };
        Ok(pg_ptr(make_int_const(ty, is_i32, val)?))
    }
    fn ts_pl_interval_safe(
        &mut self,
        is_tstz: bool,
        ts_const: PgPtr,
        step_const: PgPtr,
    ) -> Result<Option<i64>, SiftError> {
        let fl = 1u64 | if is_tstz { 0 } else { 2 };
        let o = pg::evaluate_step(
            fl,
            1,
            ts_const.raw.cast(),
            ts_const.raw.cast(),
            step_const.raw.cast(),
        )?;
        Ok((o.ok != 0).then_some(o.next as i64))
    }
    fn unwrap_date_trunc_arg(&mut self, n: PgPtr) -> Result<DateTruncArg, SiftError> {
        let p = ptr_u(n);
        if p == 0 || node_tags(p).1 != NK_FUNC {
            return Ok(DateTruncArg::default());
        }
        let fid = read::func_id(p) as u32;
        let args = read::func_args(p);
        if (fid != F_DATE_TRUNC_TEXT_TIMESTAMP && fid != F_DATE_TRUNC_TEXT_TIMESTAMPTZ)
            || p_list_len(args) != 2
            || !trunc_unit_year_or_finer_rs(p_list_nth(args, 0))?
        {
            return Ok(DateTruncArg::default());
        }
        let a1 = p_list_nth(args, 1);
        if node_tags(a1).1 != NK_FUNC {
            return Ok(DateTruncArg::default());
        }
        let cfid = read::func_id(a1) as u32;
        let cargs = read::func_args(a1);
        if (cfid != F_TIMESTAMP_DATE && cfid != F_TIMESTAMPTZ_DATE) || p_list_len(cargs) != 1 {
            return Ok(DateTruncArg::default());
        }
        let dc = p_list_nth(cargs, 0);
        if node_tags(dc).1 != NK_CONST {
            return Ok(DateTruncArg::default());
        }
        let ci = pg::constant_value(dc as *mut _, 0)?;
        if ci.is_null != 0 || ci.ty as u32 != sift_abi::pg::DATEOID || ci.finite == 0 {
            return Ok(DateTruncArg::default());
        }
        Ok(DateTruncArg {
            fn_kind: if fid == F_DATE_TRUNC_TEXT_TIMESTAMP {
                1
            } else {
                2
            },
            unit: pg_ptr(p_list_nth(args, 0)),
            date_adt: ci.value as i32,
        })
    }
    fn eval_date_trunc_step(
        &mut self,
        fn_kind: u8,
        unit: PgPtr,
        d1_adt: i32,
        d2_adt: i32,
        step_const: PgPtr,
    ) -> Result<(i64, i64, i64), SiftError> {
        let o = pg::timestamp_bounds(
            u64::from(fn_kind),
            unit.raw.cast(),
            step_const.raw.cast(),
            d1_adt as i64,
            d2_adt as i64,
        )?;
        Ok((o.lo as i64, o.hi as i64, o.next as i64))
    }
    fn calendar_endpoint(&mut self, n: PgPtr) -> Result<Option<(i64, i64)>, SiftError> {
        run_calendar_endpoint(self, n)
    }
}
impl CtePropsHost for PgCteHost {
    fn resolve_values_rtes(&mut self, q: PgPtr, outer: PgPtr) -> Result<PgPtr, SiftError> {
        Ok(pg_ptr(resolve_values_rtes_rs(ptr_u(q), ptr_u(outer))?))
    }
    fn rte_values_lists(&self, rte: PgPtr) -> PgPtr {
        pg_ptr(client::fd_get(rte.raw.cast(), FD_RTE_VALUES))
    }
    fn rtf_funcexpr(&self, rtf: PgPtr) -> PgPtr {
        pg_ptr(client::fd_get(rtf.raw.cast(), FD_RTF_EXPR))
    }
    fn subst_series_expr(
        &mut self,
        expr: PgPtr,
        varno: u32,
        keep_varno: u32,
        fn_varno: u32,
        fn_ptr: PgPtr,
        fn_val: PgPtr,
        row: PgPtr,
    ) -> Result<Option<PgPtr>, SiftError> {
        Ok(series_subst_mutator(
            ptr_u(expr),
            varno,
            keep_varno,
            fn_varno,
            ptr_u(fn_ptr),
            ptr_u(fn_val),
            ptr_u(row),
        )?
        .map(pg_ptr))
    }
    fn fold_spine_expr(&mut self, expr: PgPtr) -> Result<Option<PgPtr>, SiftError> {
        let (ok, res) = run_fold_consts(self, expr, 2, 0)?;
        Ok(ok.then_some(res))
    }
    fn fold_values_expr(&mut self, expr: PgPtr) -> Result<Option<PgPtr>, SiftError> {
        Ok(fold_values_expr(ptr_u(expr))?.map(pg_ptr))
    }
    fn contain_var_clause(&mut self, expr: PgPtr) -> Result<bool, SiftError> {
        Ok(expressions::has_vars(expr)? != 0)
    }
    fn unwrap_series_tracked_col(&self, tlist: PgPtr, att: i16) -> PgPtr {
        let te = expressions::target_by_resno(tlist, att as i64 as u64)
            .map(ptr_u)
            .unwrap_or(0);
        let mut ex = if te != 0 && read::tle_resjunk(te) == 0 {
            read::tle_expr(te)
        } else {
            0
        };
        for _ in 0..8 {
            if ex == 0 {
                break;
            }
            let (_, k, _) = node_tags(ex);
            if k == NK_RELABEL {
                ex = fd_get(ex, FD_RELABEL_ARG);
            } else if k == NK_FUNC {
                let args = read::func_args(ex);
                let fid = read::func_id(ex) as u32;
                if p_list_len(args) == 1
                    && matches!(
                        fid,
                        F_DATE_TIMESTAMPTZ
                            | F_DATE_TIMESTAMP
                            | F_TIMESTAMPTZ_DATE
                            | F_TIMESTAMP_DATE
                    )
                {
                    ex = p_list_nth(args, 0);
                } else {
                    break;
                }
            } else {
                break;
            }
        }
        pg_ptr(ex)
    }
    fn series_column_ref(
        &mut self,
        rq: PgPtr,
        r1: u32,
        r2: u32,
        values_lists: PgPtr,
        tracked: PgPtr,
    ) -> Result<bool, SiftError> {
        run_series_column_ref_rs(ptr_u(rq), r1, r2, ptr_u(values_lists), ptr_u(tracked))
    }
    fn series_multi_ok(
        &mut self,
        rq: PgPtr,
        values_lists: PgPtr,
        r1: u32,
        r2: u32,
        rtf: PgPtr,
        tracked: PgPtr,
    ) -> Result<bool, SiftError> {
        run_series_multi_ok_rs(
            ptr_u(rq),
            ptr_u(values_lists),
            r1,
            r2,
            0,
            ptr_u(rtf),
            ptr_u(tracked),
        )
    }
    fn series_safe_step(&mut self, expr: PgPtr) -> Result<SeriesSafeStep, SiftError> {
        let p = ptr_u(expr);
        let (_, k, _) = node_tags(p);
        let mut out = SeriesSafeStep::default();
        if k == NK_CONST {
            out.kind = 1;
        } else if k == NK_VAR {
            out.kind = 2;
        } else if k == NK_RELABEL {
            out.kind = 3;
            out.child = pg_ptr(fd_get(p, FD_RELABEL_ARG));
        } else if k == NK_FUNC || k == NK_OP {
            let fid = if k == NK_FUNC {
                read::func_id(p) as u32
            } else {
                expressions::operator_function(read::op_no(p))? as u32
            };
            let args = fd_get(
                p,
                if k == NK_FUNC {
                    FD_FE_ARGS
                } else {
                    FD_OPER_ARGS
                },
            );
            let na = p_list_len(args);
            if matches!(
                fid,
                F_DATE_TIMESTAMPTZ | F_DATE_TIMESTAMP | F_TIMESTAMPTZ_DATE | F_TIMESTAMP_DATE
            ) && na == 1
            {
                out.kind = 3;
                out.child = pg_ptr(p_list_nth(args, 0));
            } else if matches!(
                fid,
                F_DATE_PL_INTERVAL | F_DATE_MI_INTERVAL | F_INTERVAL_PL_DATE
            ) && na == 2
            {
                let iv_first = fid == F_INTERVAL_PL_DATE;
                let iv = p_list_nth(args, if iv_first { 0 } else { 1 });
                if node_tags(iv).1 == NK_CONST && read::const_type(iv) as u32 == INTERVALOID {
                    out.child = pg_ptr(p_list_nth(args, if iv_first { 1 } else { 0 }));
                    out.kind = 4;
                    let ci = pg::constant_value(iv as *mut _, 0)?;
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
    fn expr_const_free_quiet(&mut self, expr: PgPtr) -> Result<bool, SiftError> {
        let p = ptr_u(expr);
        Ok(expressions::has_vars(pg_ptr(p))? == 0
            && expressions::has_subplans(pg_ptr(p))? == 0
            && !pg_contain_volatile(expr)?
            && checks::may_raise(pg_ptr(p))? == 0)
    }
    fn tle_expr(&self, te: PgPtr) -> PgPtr {
        pg_ptr(read::tle_expr(ptr_u(te)))
    }
    fn exists_sublink_query(&self, c: PgPtr) -> PgPtr {
        if client::fd_get(c.raw.cast(), FD_SL_TYPE) == PG_SL_EXISTS
            && client::fd_get(c.raw.cast(), FD_SL_TESTEXPR) == 0
        {
            pg_ptr(client::fd_get(c.raw.cast(), FD_SL_SUBSELECT))
        } else {
            PgPtr::default()
        }
    }
    fn quals_ec_safe_seen(
        &mut self,
        quals: PgPtr,
        flags: u8,
        seen: &mut Vec<PgPtr>,
    ) -> Result<bool, SiftError> {
        let in_l = ptr_u(pg_list_from(seen.iter().copied())?);
        let (ok, new_l) = run_quals_ec_safe_seen_rs(ptr_u(quals), flags, in_l)?;
        *seen = p_list_vec(new_l).into_iter().map(pg_ptr).collect();
        p_list_free(new_l);
        Ok(ok)
    }
    fn and_clauses(&mut self, quals: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let lp = ptr_u(expressions::implicit_ands(quals)?);
        Ok(p_list_vec(lp).into_iter().map(pg_ptr).collect())
    }
    fn qual_is_strict_or_nulltest(&mut self, qual: PgPtr) -> Result<bool, SiftError> {
        Ok(client::node_tags(qual.raw.cast(), false).1 == NK_NULLTEST
            || checks::nonstrict(qual)? == 0)
    }
    fn pull_vars(&mut self, expr: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let lp = ptr_u(expressions::pull_vars(expr)?);
        Ok(p_list_vec(lp).into_iter().map(pg_ptr).collect())
    }
    fn remap_seen_lhs_step(
        &mut self,
        prev: PgPtr,
        cur_rti: u32,
        sub_tlist: PgPtr,
        depth: i32,
    ) -> Result<Option<(PgPtr, bool)>, SiftError> {
        let mut ok = true;
        let mut other = false;
        let mapped = mutate_expr(ptr_u(prev), &mut |n| {
            if !ok {
                return Ok(Some(0));
            }
            let (_, k, _) = node_tags(n);
            if k == NK_VAR {
                if read::var_levelsup(n) != 0 || read::var_no(n) as u32 != cur_rti {
                    let outer = ptr_u(expressions::copy_node(pg_ptr(n))?);
                    fd_set(outer, FD_VAR_LVLSUP, read::var_levelsup(outer) + 1)?;
                    other = true;
                    return Ok(Some(outer));
                }
                let att = read::var_attno(n) as i32;
                let te = if att > 0 {
                    ptr_u(expressions::target_by_resno(sub_tlist, att as u64)?)
                } else {
                    0
                };
                if te == 0 || read::tle_resjunk(te) != 0 {
                    ok = false;
                    return Ok(Some(0));
                }
                let e = unwrap_relabel(read::tle_expr(te));
                return Ok(Some(ptr_u(expressions::copy_node(pg_ptr(e))?)));
            }
            if matches!(k, NK_PARAM | NK_SUBLINK | NK_QUERY) {
                ok = false;
                return Ok(Some(0));
            }
            Ok(None)
        })?;
        if !ok || mapped == 0 {
            return Ok(None);
        }
        let (fok, folded) = run_fold_consts(self, pg_ptr(mapped), 2, depth)?;
        if !fok || expressions::vars_at_level(folded, 0)? == 0 {
            return Ok(None);
        }
        Ok(Some((pg_ptr(unwrap_relabel(ptr_u(folded))), other)))
    }
    fn match_srf_rte(
        &mut self,
        body: PgPtr,
        reader_varno: u32,
        fn_rte: PgPtr,
        depth: i32,
        er: PgPtr,
        er_depth: i32,
        tvars: PgPtr,
    ) -> Result<bool, SiftError> {
        let (fr, rr) = (ptr_u(fn_rte), ptr_u(er));
        if fr == 0
            || rr == 0
            || read::rte_kind(fr) != PG_RTE_FUNCTION
            || read::rte_kind(rr) != PG_RTE_FUNCTION
            || fd_get(fr, FD_RTE_SEC_QUALS) != 0
            || fd_get(rr, FD_RTE_SEC_QUALS) != 0
            || fd_get(fr, FD_RTE_FUNCORD) != fd_get(rr, FD_RTE_FUNCORD)
        {
            return Ok(false);
        }
        let ffns = fd_get(fr, FD_RTE_FUNCS);
        let rfns = fd_get(rr, FD_RTE_FUNCS);
        if p_list_len(ffns) != 1 || p_list_len(rfns) != 1 {
            return Ok(false);
        }
        let rd_rtf = p_list_nth(ffns, 0);
        let er_rtf = p_list_nth(rfns, 0);
        if fd_get(rd_rtf, FD_RTF_PARAMS) != 0
            || fd_get(er_rtf, FD_RTF_PARAMS) != 0
            || fd_get(rd_rtf, FD_RTF_COLCNT) != fd_get(er_rtf, FD_RTF_COLCNT)
            || !pg_equal(
                pg_ptr(fd_get(rd_rtf, FD_RTF_COLNAMES)),
                pg_ptr(fd_get(er_rtf, FD_RTF_COLNAMES)),
            )?
            || !pg_equal(
                pg_ptr(fd_get(rd_rtf, FD_RTF_COLTYPES)),
                pg_ptr(fd_get(er_rtf, FD_RTF_COLTYPES)),
            )?
            || !pg_equal(
                pg_ptr(fd_get(rd_rtf, FD_RTF_COLTYPMODS)),
                pg_ptr(fd_get(er_rtf, FD_RTF_COLTYPMODS)),
            )?
            || !pg_equal(
                pg_ptr(fd_get(rd_rtf, FD_RTF_COLCOLLS)),
                pg_ptr(fd_get(er_rtf, FD_RTF_COLCOLLS)),
            )?
        {
            return Ok(false);
        }
        let rd_fn = fd_get(rd_rtf, FD_RTF_EXPR);
        let er_fn = fd_get(er_rtf, FD_RTF_EXPR);
        if node_tags(rd_fn).1 != NK_FUNC
            || node_tags(er_fn).1 != NK_FUNC
            || !no_sql_func(rfns)?
            || !no_sql_func(ffns)?
        {
            return Ok(false);
        }
        if read::func_id(rd_fn) != read::func_id(er_fn)
            || fd_get(rd_fn, FD_FE_RETTYPE) != fd_get(er_fn, FD_FE_RETTYPE)
            || fd_get(rd_fn, FD_FE_COLLID) != fd_get(er_fn, FD_FE_COLLID)
            || fd_get(rd_fn, FD_FE_INCOLLID) != fd_get(er_fn, FD_FE_INCOLLID)
            || fd_get(rd_fn, FD_FE_VARIADIC) != fd_get(er_fn, FD_FE_VARIADIC)
        {
            return Ok(false);
        }
        let Some(rem) = remap_reader_expr(
            read::func_args(rd_fn),
            ptr_u(body),
            reader_varno,
            depth,
            false,
        )?
        else {
            return Ok(false);
        };
        let (fok, rem_f) = run_fold_consts(self, pg_ptr(rem), 2, 0)?;
        if !fok {
            return Ok(false);
        }
        let rvars = ptr_u(expressions::varnos(rem_f)?);
        let args_match = expressions::bitmap_subset(pg_ptr(rvars), tvars)? != 0;
        p_bms_free(rvars);
        if !args_match {
            return Ok(false);
        }
        let er_args_raw = read::func_args(er_fn);
        let bad_ev = walk_expr(er_args_raw, true, &mut |n| {
            let (_, k, _) = node_tags(n);
            if k == NK_VAR {
                let bad = (read::var_levelsup(n) as i32) != er_depth
                    || (read::var_attno(n) as i32) <= 0
                    || !p_bms_empty(read::var_nulling(n));
                return Ok(if bad { WalkCtrl::Stop } else { WalkCtrl::Skip });
            }
            if matches!(
                k,
                NK_PARAM | NK_SUBLINK | NK_QUERY | NK_AGGREF | NK_WINFUNC | NK_GF | NK_PHV
            ) {
                return Ok(WalkCtrl::Stop);
            }
            Ok(WalkCtrl::Recurse)
        })?;
        if bad_ev {
            return Ok(false);
        }
        let er_args = ptr_u(expressions::copy_node(pg_ptr(er_args_raw))?);
        pg::ast_increment_levels(er_args as *mut _, i64::from(-er_depth), i64::from(er_depth))?;
        let (eok, er_f) = run_fold_consts(self, pg_ptr(er_args), 2, 0)?;
        Ok(eok && pg_equal(er_f, rem_f)?)
    }
    fn exists_body_quiet_without_srf(
        &mut self,
        parents_tf: PgPtr,
        body: PgPtr,
        sq: PgPtr,
        path_rtis: &[u32],
        safe_queries: PgPtr,
    ) -> Result<bool, SiftError> {
        let chk_sq = ptr_u(expressions::copy_node(sq)?);
        let mut cq = chk_sq;
        for &rti in &path_rtis[..path_rtis.len().saturating_sub(1)] {
            let rte = p_list_nth(read::query_rtable(cq), (rti as usize).saturating_sub(1));
            cq = fd_get(rte, FD_RTE_SUBQUERY);
        }
        if let Some(&last_rti) = path_rtis.last() {
            let rte = p_list_nth(
                read::query_rtable(cq),
                (last_rti as usize).saturating_sub(1),
            );
            fd_set(rte, FD_RTE_FUNCS, 0)?;
        }
        if pg_contain_volatile(pg_ptr(chk_sq))? || checks::query_extern_param(pg_ptr(chk_sq))? != 0
        {
            return Ok(false);
        }
        let l1 = p_lappend(0, chk_sq)?;
        let raises = checks::body_raises(parents_tf, body, pg_ptr(l1), safe_queries, 0)? != 0;
        p_list_free(l1);
        Ok(!raises)
    }
}
