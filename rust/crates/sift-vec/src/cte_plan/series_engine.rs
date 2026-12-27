//! Full safe-Rust engine for `src/agg/plan/cte_read_series.c` built on
//! [`PgAstHost`] (`#![forbid(unsafe_code)]`).

use crate::cte_plan::left_engine::run_rte_subquery;
use crate::cte_plan::pg::EX_EQUAL;
use crate::cte_plan::pg::EX_GET_TLE;
use crate::cte_plan::pg::EX_MAY_RAISE;
use crate::cte_plan::pg::EX_OUTER_REF;
use crate::cte_plan::pg::EX_PULL_VARNOS;
use crate::cte_plan::pg::EX_REPLACES;
use crate::cte_plan::pg::EX_SORTS_RAISE;
use crate::cte_plan::pg::EX_VOLATILE;
use crate::cte_plan::pg::PG_FIELDS;
use crate::cte_plan::pg::PG_RTE;
use crate::cte_plan::pg::PgAstExt;
use crate::cte_plan::pg::PgAstHost;
use crate::cte_plan::pg::RF_HAS_SEC;
use crate::cte_plan::pg::RF_LATERAL;
use crate::cte_plan::pg::RF_SEC_BARRIER;
use crate::cte_plan::pg::RK_VALUES;
use crate::cte_plan::pg::TAG_CONST;
use crate::cte_plan::pg::TAG_FUNC;
use crate::cte_plan::pg::TAG_LIST;
use crate::cte_plan::pg::TAG_VAR;
use crate::cte_plan::series::eval_series_cmp_multi;
use crate::cte_plan::series::eval_series_int;
use crate::cte_plan::series::eval_series_numeric_p1;
use crate::cte_plan::series::eval_series_ts_p1;
use crate::cte_plan::series::series_distinct_vals_ok;
use crate::cte_plan::series::simple_values_query_ok;
use crate::cte_plan::series::values_inspect_finish;

/// Module-local extension ops for `cte_read_series.c` (`op >= 300`).
pub(crate) const SEXT_FIND_SRF: u32 = 300;
pub(crate) const SEXT_SUBST_ROW: u32 = 301;
pub(crate) const SEXT_REPLACE_PTR: u32 = 302;
pub(crate) const SEXT_FOLD_VALUES: u32 = 303;
pub(crate) const SEXT_MAKE_CASETEST: u32 = 304;
pub(crate) const SEXT_SERIES_FN_INFO: u32 = 305;
pub(crate) const SEXT_SERIES_NUM_P1: u32 = 306;
pub(crate) const SEXT_SERIES_NUM_P2: u32 = 307;
pub(crate) const SEXT_SERIES_TS_P1: u32 = 308;
pub(crate) const SEXT_SERIES_TS_P2: u32 = 309;
pub(crate) const SEXT_MAKE_CONST: u32 = 310;
pub(crate) const SEXT_FOLD_TARGET: u32 = 311;
pub(crate) const SEXT_SERIES_EVAL_FN: u32 = 312;
pub(crate) const SEXT_IS_DATE_TS_FN: u32 = 313;

fn add_distinct_const<H: PgAstHost>(
    h: &mut H,
    vals: &mut Vec<u64>,
    folded: u64,
) -> Result<(), H::Error> {
    if folded == 0 || h.tag(folded)? != TAG_CONST || h.pg(PG_FIELDS, folded, 0, 6)?[0] != 0 {
        return Ok(());
    }
    for &prev in vals.iter() {
        if h.expr_bool(EX_EQUAL, prev, folded)? {
            return Ok(());
        }
    }
    vals.push(folded);
    Ok(())
}

/// Safe-Rust implementation of `simple_values_query(q, allow_srfs)`.
pub(crate) fn run_simple_values_query<H: PgAstHost>(
    h: &mut H,
    q: u64,
    allow_srfs: bool,
) -> Result<bool, H::Error> {
    if q == 0 {
        return Ok(false);
    }
    let qi = h.qinfo(q)?;
    let bad = h.expr_bool(EX_VOLATILE, qi[3], 0)?
        || h.expr_bool(EX_REPLACES, qi[3], 0)?
        || h.expr_bool(EX_OUTER_REF, qi[3], 0)?;
    Ok(simple_values_query_ok(qi[0], allow_srfs, bad))
}

/// Safe-Rust implementation of `eval_series_row`.
///
/// Returns `(ok, nonempty, raises, multi, first, second)`.
#[allow(clippy::type_complexity)]
pub(crate) fn run_eval_series_row<H: PgAstHost>(
    h: &mut H,
    funcid: u32,
    args: u64,
    need_multi: bool,
) -> Result<(bool, bool, bool, bool, u64, u64), H::Error> {
    let na = h.list_len(args)?;
    if !(2..=3).contains(&na) {
        return Ok((false, false, true, false, 0, 0));
    }
    for i in 0..na {
        if h.tag(h.list_nth(args, i)?)? != TAG_CONST {
            return Ok((false, false, true, false, 0, 0));
        }
    }
    let c0 = h.list_nth(args, 0)?;
    let c1 = h.list_nth(args, 1)?;
    let c2 = if na == 3 { h.list_nth(args, 2)? } else { 0 };
    let f0 = h.pg(PG_FIELDS, c0, 0, 6)?;
    let f1 = h.pg(PG_FIELDS, c1, 0, 6)?;
    let f2 = if c2 != 0 {
        h.pg(PG_FIELDS, c2, 0, 6)?
    } else {
        [0; 4]
    };
    if f0[0] != 0 || f1[0] != 0 || (c2 != 0 && f2[0] != 0) {
        return Ok((true, false, false, false, 0, 0));
    }
    let kind = h.ext(
        SEXT_SERIES_FN_INFO,
        u64::from(funcid),
        0,
        0,
        &[],
        &[],
        &mut [],
    )?[0];
    let nonemp;
    let mut multi = false;
    let mut second = 0u64;
    match kind {
        1 | 2 => {
            let is_i4 = kind == 1;
            let start = if is_i4 {
                f0[2] as i32 as i64
            } else {
                f0[2] as i64
            };
            let stop = if is_i4 {
                f1[2] as i32 as i64
            } else {
                f1[2] as i64
            };
            let step = if c2 == 0 {
                1
            } else if is_i4 {
                f2[2] as i32 as i64
            } else {
                f2[2] as i64
            };
            let (ok, ne, mu, sec) = eval_series_int(start, stop, step);
            if !ok {
                return Ok((false, false, true, false, 0, 0));
            }
            nonemp = ne;
            multi = mu;
            if nonemp && need_multi && multi {
                second = h.ext(
                    SEXT_MAKE_CONST,
                    f0[1],
                    sec as u64,
                    if is_i4 { 1 } else { 2 },
                    &[],
                    &[],
                    &mut [],
                )?[0];
            }
        }
        3 => {
            let p1 = h.ext(
                SEXT_SERIES_NUM_P1,
                c0,
                c1,
                i32::from(c2 != 0),
                &[c2],
                &[],
                &mut [],
            )?;
            let (ok, ne) = eval_series_numeric_p1(p1[0] != 0, p1[1] as i32, p1[2] as i32);
            if !ok {
                return Ok((false, false, true, false, 0, 0));
            }
            nonemp = ne;
            if nonemp {
                let p2 = h.ext(
                    SEXT_SERIES_NUM_P2,
                    c0,
                    c1,
                    i32::from(need_multi),
                    &[c2],
                    &[],
                    &mut [],
                )?;
                if p2[0] == 0 {
                    return Ok((false, false, true, false, 0, 0));
                }
                if need_multi {
                    multi = eval_series_cmp_multi(p1[1] as i32, p2[1] as i32);
                    if multi {
                        second = p2[2];
                    }
                }
            }
        }
        4 | 5 => {
            let p1 = h.ext(SEXT_SERIES_TS_P1, c0, c1, 0, &[c2], &[], &mut [])?;
            let any_nf = (p1[0] & 1) != 0;
            let iv_month = (p1[0] >> 32) as i32;
            let iv_day = p1[1] as i32;
            let step_cmp = (p1[1] >> 32) as i32;
            let iv_time = p1[2] as i64;
            let (ok, ne) = eval_series_ts_p1(
                any_nf,
                iv_month,
                iv_day,
                iv_time,
                step_cmp,
                f0[2] as i64,
                f1[2] as i64,
            );
            if !ok {
                return Ok((false, false, true, false, 0, 0));
            }
            nonemp = ne;
            if nonemp {
                let p2 = h.ext(
                    SEXT_SERIES_TS_P2,
                    c0,
                    c1,
                    i32::from(need_multi) | (if kind == 4 { 2 } else { 0 }),
                    &[c2],
                    &[],
                    &mut [],
                )?;
                if p2[0] == 0 {
                    return Ok((false, false, true, false, 0, 0));
                }
                if need_multi {
                    multi = eval_series_cmp_multi(step_cmp, p2[1] as i32);
                    if multi {
                        second = p2[2];
                    }
                }
            }
        }
        _ => return Ok((false, false, true, false, 0, 0)),
    }
    let first = if nonemp { c0 } else { 0 };
    Ok((true, nonemp, false, multi, first, second))
}

fn eval_values_targetlist<H: PgAstHost>(
    h: &mut H,
    q: u64,
    rti: i32,
    inner_rows: u64,
) -> Result<u64, H::Error> {
    let mut rows_out = 0u64;
    let nr = h.list_len(inner_rows)?;
    let tl = h.qinfo(q)?[3];
    let ntl = h.list_len(tl)?;
    for r in 0..nr {
        let row = h.list_nth(inner_rows, r)?;
        let mut mrow = 0u64;
        for t in 0..ntl {
            let te = h.list_nth(tl, t)?;
            let tf = h.pg(PG_FIELDS, te, 0, 4)?;
            if tf[2] != 0 {
                continue;
            }
            let sr = h.ext(SEXT_SUBST_ROW, tf[0], row, rti, &[], &[], &mut [])?;
            if sr[0] == 0 {
                return Ok(0);
            }
            let fr = h.ext(SEXT_FOLD_VALUES, sr[1], 0, 0, &[], &[], &mut [])?;
            if fr[0] == 0 || h.expr_bool(EX_MAY_RAISE, fr[1], 0)? {
                return Ok(0);
            }
            mrow = h.list_append(mrow, fr[1])?;
        }
        rows_out = h.list_append(rows_out, mrow)?;
    }
    Ok(rows_out)
}

/// Safe-Rust implementation of `sift_cte_resolve_rte_values_rows`.
pub fn run_resolve_rte_values_rows<H: PgAstHost>(
    h: &mut H,
    q: u64,
    rte: u64,
    outer_queries: &[u64],
    depth: i32,
) -> Result<u64, H::Error> {
    if depth >= 16 || q == 0 || rte == 0 {
        return Ok(0);
    }
    let ri = h.pg(PG_RTE, rte, 0, 0)?;
    let rf = ri[0];
    if (rf & (RF_HAS_SEC | RF_SEC_BARRIER | RF_LATERAL)) != 0 {
        return Ok(0);
    }
    if (rf & 0xF) == RK_VALUES {
        let vlists = ri[1];
        if vlists == 0
            || h.expr_bool(EX_VOLATILE, vlists, 0)?
            || h.expr_bool(EX_REPLACES, vlists, 0)?
            || h.expr_bool(EX_OUTER_REF, vlists, 0)?
        {
            return Ok(0);
        }
        return Ok(vlists);
    }
    let rtable = h.qinfo(q)?[1];
    let nr = h.list_len(rtable)?;
    let mut rti = 0i32;
    for i in 0..nr {
        if h.list_nth(rtable, i)? == rte {
            rti = i + 1;
            break;
        }
    }
    if rti < 1 {
        return Ok(0);
    }
    let mut stack = Vec::with_capacity(outer_queries.len() + 1);
    stack.push(q);
    stack.extend_from_slice(outer_queries);
    let Some((cq, sub_stack)) = run_rte_subquery(h, q, &stack, rti, false)? else {
        return Ok(0);
    };
    let sub_outer = if sub_stack.len() > 1 {
        &sub_stack[1..]
    } else {
        &[]
    };
    if !run_simple_values_query(h, cq, false)? {
        return Ok(0);
    }
    let cq2 = h.qinfo2(cq)?;
    if cq2[3] != 0 && h.expr_bool(EX_SORTS_RAISE, cq, 0)? {
        return Ok(0);
    }
    let cqi = h.qinfo(cq)?;
    let fl = h.pg(PG_FIELDS, cqi[2], 0, 1)?[0];
    let crti = h.pg(PG_FIELDS, h.list_nth(fl, 0)?, 0, 0)?[0] as i32;
    if crti < 1 || crti > h.list_len(cqi[1])? {
        return Ok(0);
    }
    let inner_rte = h.list_nth(cqi[1], crti - 1)?;
    let inner_rows = run_resolve_rte_values_rows(h, cq, inner_rte, sub_outer, depth + 1)?;
    if inner_rows == 0 {
        return Ok(0);
    }
    eval_values_targetlist(h, cq, crti, inner_rows)
}

/// Safe-Rust implementation of `values_query_inspect`.
///
/// Returns `(nonempty, quiet, multi_ok)`.
pub fn run_values_query_inspect<H: PgAstHost>(
    h: &mut H,
    q: u64,
    outer_queries: &[u64],
    tracked_atts: &[i32],
    want_multi: bool,
    allow_series: bool,
) -> Result<(bool, bool, bool), H::Error> {
    if !run_simple_values_query(h, q, true)? {
        return Ok((false, false, false));
    }
    let qi = h.qinfo(q)?;
    let fl = h.pg(PG_FIELDS, qi[2], 0, 1)?[0];
    let rti = h.pg(PG_FIELDS, h.list_nth(fl, 0)?, 0, 0)?[0] as i32;
    if rti < 1 || rti > h.list_len(qi[1])? {
        return Ok((false, false, false));
    }
    let rte = h.list_nth(qi[1], rti - 1)?;
    let values_rows = run_resolve_rte_values_rows(h, q, rte, outer_queries, 0)?;
    if values_rows == 0 {
        return Ok((false, false, false));
    }
    let sf = h.ext(SEXT_FIND_SRF, qi[3], 0, 0, &[], &[], &mut [])?;
    let srf_count = sf[0] as i32;
    let series_fn = sf[1];
    let srf_bad = sf[2] != 0;
    let has_target_srfs = (qi[0] & crate::cte_plan::QF_TARGET_SRFS) != 0;
    if srf_bad || (has_target_srfs && (srf_count != 1 || series_fn == 0)) {
        return Ok((false, false, false));
    }
    let mut all_quiet = true;
    if h.qinfo2(q)?[3] != 0 && h.expr_bool(EX_SORTS_RAISE, q, 0)? {
        all_quiet = false;
    }
    let mut multi_ok = want_multi && !tracked_atts.is_empty();
    let ntracked = if multi_ok { tracked_atts.len() } else { 0 };
    let mut tes = Vec::with_capacity(ntracked);
    let mut is_srf = vec![0u8; ntracked];
    let mut vals: Vec<Vec<u64>> = vec![Vec::new(); ntracked];
    if multi_ok {
        for (idx, &att) in tracked_atts.iter().enumerate() {
            let te = h.expr_u64(EX_GET_TLE, qi[3], att as u64)?;
            let ft = h.ext(SEXT_FOLD_TARGET, te, values_rows, rti, &[0], &[], &mut [])?;
            if ft[0] == 0 {
                return Ok((false, false, false));
            }
            if series_fn != 0 {
                let hs = h.ext(SEXT_FIND_SRF, ft[1], 0, 0, &[], &[], &mut [])?;
                is_srf[idx] = u8::from(hs[0] > 0);
            }
            tes.push(te);
        }
    }
    let mut any_nonempty = false;
    let mut total_emitted = 0i32;
    let nrows = h.list_len(values_rows)?;
    let ntl = h.list_len(qi[3])?;
    let series_ff = if series_fn != 0 {
        h.pg(PG_FIELDS, series_fn, 0, 9)?
    } else {
        [0; 4]
    };
    for r in 0..nrows {
        let row = h.list_nth(values_rows, r)?;
        let mut row_nonempty = series_fn == 0;
        let mut row_multi = false;
        let mut first = 0u64;
        let mut second = 0u64;
        if series_fn != 0 {
            let sr = h.ext(SEXT_SUBST_ROW, series_ff[0], row, rti, &[], &[], &mut [])?;
            if sr[0] == 0 || h.tag(sr[1])? != TAG_LIST {
                return Ok((false, false, false));
            }
            let na = h.list_len(sr[1])?;
            let mut args_folded = 0u64;
            for ai in 0..na {
                let af = h.ext(
                    SEXT_FOLD_VALUES,
                    h.list_nth(sr[1], ai)?,
                    0,
                    0,
                    &[],
                    &[],
                    &mut [],
                )?;
                if af[0] == 0 {
                    return Ok((false, false, false));
                }
                args_folded = h.list_append(args_folded, af[1])?;
            }
            let (ok, ne, raises, mu, fi, se) =
                run_eval_series_row(h, series_ff[1] as u32, args_folded, want_multi)?;
            if !ok || raises {
                return Ok((false, false, false));
            }
            row_nonempty = ne;
            row_multi = mu;
            first = fi;
            second = se;
            any_nonempty |= row_nonempty;
        }
        for ti in 0..ntl {
            let te = h.list_nth(qi[3], ti)?;
            let expr = h.pg(PG_FIELDS, te, 0, 4)?[0];
            let has_s =
                series_fn != 0 && h.ext(SEXT_FIND_SRF, expr, 0, 0, &[], &[], &mut [])?[0] > 0;
            if has_s {
                let ct = h.ext(SEXT_MAKE_CASETEST, series_fn, 0, 0, &[], &[], &mut [])?[0];
                let rep = h.ext(SEXT_REPLACE_PTR, expr, series_fn, 0, &[ct], &[], &mut [])?[0];
                let sr = h.ext(SEXT_SUBST_ROW, rep, row, rti, &[], &[], &mut [])?;
                if sr[0] == 0 {
                    all_quiet = false;
                } else if let Some(folded) = h.fold_spine(sr[1])? {
                    if h.expr_bool(EX_MAY_RAISE, folded, 0)? {
                        all_quiet = false;
                    }
                } else {
                    all_quiet = false;
                }
            } else {
                let sr = h.ext(SEXT_SUBST_ROW, expr, row, rti, &[], &[], &mut [])?;
                if sr[0] == 0 {
                    return Ok((false, false, false));
                }
                let fr = h.ext(SEXT_FOLD_VALUES, sr[1], 0, 0, &[], &[], &mut [])?;
                if fr[0] == 0 {
                    return Ok((false, false, false));
                }
                if h.expr_bool(EX_MAY_RAISE, fr[1], 0)? {
                    all_quiet = false;
                }
            }
        }
        if multi_ok && row_nonempty {
            total_emitted += if row_multi { 2 } else { 1 };
            for i in 0..ntracked {
                if !multi_ok {
                    break;
                }
                let npass = if is_srf[i] != 0 && row_multi && second != 0 {
                    2
                } else {
                    1
                };
                for pass in 0..npass {
                    let mut expr = h.pg(PG_FIELDS, tes[i], 0, 4)?[0];
                    if is_srf[i] != 0 {
                        let repl = if pass == 0 { first } else { second };
                        if repl == 0 {
                            multi_ok = false;
                            break;
                        }
                        expr =
                            h.ext(SEXT_REPLACE_PTR, expr, series_fn, 0, &[repl], &[], &mut [])?[0];
                    }
                    let sr = h.ext(SEXT_SUBST_ROW, expr, row, rti, &[], &[], &mut [])?;
                    if sr[0] == 0 {
                        multi_ok = false;
                        break;
                    }
                    let fr = h.ext(SEXT_FOLD_VALUES, sr[1], 0, 0, &[], &[], &mut [])?;
                    if fr[0] == 0 || h.expr_bool(EX_MAY_RAISE, fr[1], 0)? {
                        multi_ok = false;
                        break;
                    }
                    add_distinct_const(h, &mut vals[i], fr[1])?;
                }
            }
        }
    }
    let counts: Vec<i32> = vals.iter().map(|v| v.len() as i32).collect();
    Ok(values_inspect_finish(
        series_fn != 0,
        any_nonempty,
        all_quiet,
        multi_ok,
        allow_series,
        total_emitted,
        &counts,
        &is_srf,
    ))
}

fn fold_target_and_check_ref<H: PgAstHost>(
    h: &mut H,
    tl: u64,
    att: i32,
    values_lists: u64,
    rti: i32,
    fn_varno: i32,
) -> Result<Option<(u64, u64, bool)>, H::Error> {
    let te = h.expr_u64(EX_GET_TLE, tl, att as u64)?;
    let ft = h.ext(
        SEXT_FOLD_TARGET,
        te,
        values_lists,
        rti,
        &[fn_varno as u64],
        &[],
        &mut [],
    )?;
    if ft[0] == 0 {
        return Ok(None);
    }
    let refs = h.expr_u64(EX_PULL_VARNOS, ft[1], 0)?;
    let has_fn = fn_varno != 0 && h.bms_has(refs, fn_varno)?;
    h.bms_free(refs)?;
    Ok(Some((te, ft[1], has_fn)))
}

/// Safe-Rust implementation of `sift_cte_series_column_ref`.
pub fn run_series_column_ref<H: PgAstHost>(
    h: &mut H,
    q: u64,
    r1: i32,
    r2: i32,
    values_lists: u64,
    tracked: &[i32],
) -> Result<bool, H::Error> {
    if tracked.len() != 1 {
        return Ok(false);
    }
    let tl = h.qinfo(q)?[3];
    Ok(fold_target_and_check_ref(h, tl, tracked[0], values_lists, r1, r2)?.is_some_and(|x| x.2))
}

fn nonnull_series_col<H: PgAstHost>(h: &mut H, mut n: u64, rti: i32) -> Result<bool, H::Error> {
    if h.tag(n)? == TAG_FUNC {
        let ff = h.pg(PG_FIELDS, n, 0, 9)?;
        if h.ext(SEXT_IS_DATE_TS_FN, ff[1], 0, 0, &[], &[], &mut [])?[0] != 0 {
            n = h.list_nth(ff[0], 0)?;
        }
    }
    if h.tag(n)? != TAG_VAR {
        return Ok(false);
    }
    let vf = h.pg(PG_FIELDS, n, 0, 5)?;
    Ok(vf[0] as i32 == rti && vf[1] as i32 == 1 && vf[2] == 0)
}

/// Safe-Rust implementation of `sift_cte_series_multi_ok`.
#[allow(clippy::too_many_arguments)]
pub fn run_series_multi_ok<H: PgAstHost>(
    h: &mut H,
    rq: u64,
    values_lists: u64,
    rti: i32,
    fn_varno: i32,
    fn_expr: u64,
    rtf: u64,
    tracked: &[i32],
) -> Result<bool, H::Error> {
    if tracked.is_empty() || values_lists == 0 {
        return Ok(false);
    }
    let tl = h.qinfo(rq)?[3];
    if h.expr_bool(EX_VOLATILE, values_lists, 0)?
        || h.expr_bool(EX_REPLACES, values_lists, 0)?
        || h.expr_bool(EX_OUTER_REF, values_lists, 0)?
        || h.expr_bool(EX_VOLATILE, tl, 0)?
        || h.expr_bool(EX_REPLACES, tl, 0)?
        || h.expr_bool(EX_OUTER_REF, tl, 0)?
    {
        return Ok(false);
    }
    let ntracked = tracked.len();
    let mut tes = Vec::with_capacity(ntracked);
    let mut is_srf = vec![0u8; ntracked];
    let mut nonnull = vec![0u8; ntracked];
    let mut vals: Vec<Vec<u64>> = vec![Vec::new(); ntracked];
    let mut needs_sample = false;
    let mut value_column = false;
    for (idx, &att) in tracked.iter().enumerate() {
        let Some((te, folded, srf)) =
            fold_target_and_check_ref(h, tl, att, values_lists, rti, fn_varno)?
        else {
            return Ok(false);
        };
        is_srf[idx] = u8::from(srf);
        value_column |= !srf;
        if srf && nonnull_series_col(h, folded, fn_varno)? {
            nonnull[idx] = 1;
        } else if srf {
            needs_sample = true;
        }
        tes.push(te);
    }
    if !value_column {
        nonnull.fill(0);
        needs_sample = true;
    }
    let eval_target = if fn_expr != 0 {
        fn_expr
    } else {
        h.pg(PG_FIELDS, rtf, 1, 9)?[0]
    };
    let nrows = h.list_len(values_lists)?;
    let mut total = 0i32;
    for r in 0..nrows {
        let row = h.list_nth(values_lists, r)?;
        let er = h.ext(
            SEXT_SERIES_EVAL_FN,
            eval_target,
            row,
            rti,
            &[0, 0, 0, u64::from(needs_sample)],
            &[0],
            &mut [],
        )?;
        if er[0] == 0 {
            if er[3] != 0 {
                continue;
            }
            return Ok(false);
        }
        let row_multi = (er[1] & 1) != 0;
        let c0 = er[2];
        let c1 = er[3];
        total += if row_multi { 2 } else { 1 };
        for i in 0..ntracked {
            if nonnull[i] != 0 {
                continue;
            }
            let npass = if is_srf[i] != 0 && row_multi && c1 != 0 {
                2
            } else {
                1
            };
            let texpr = h.pg(PG_FIELDS, tes[i], 0, 4)?[0];
            for pass in 0..npass {
                let cval = if pass == 0 { c0 } else { c1 };
                let fr = h.ext(
                    SEXT_SERIES_EVAL_FN,
                    texpr,
                    row,
                    rti,
                    &[fn_varno as u64, fn_expr, cval, 0],
                    &[1],
                    &mut [],
                )?;
                if fr[0] == 0 {
                    return Ok(false);
                }
                let fv = h.ext(SEXT_FOLD_VALUES, fr[1], 0, 0, &[], &[], &mut [])?;
                if fv[0] == 0 {
                    return Ok(false);
                }
                add_distinct_const(h, &mut vals[i], fv[1])?;
            }
        }
    }
    let counts: Vec<i32> = vals.iter().map(|v| v.len() as i32).collect();
    Ok(total >= 2 && series_distinct_vals_ok(&counts, &is_srf, &nonnull))
}
