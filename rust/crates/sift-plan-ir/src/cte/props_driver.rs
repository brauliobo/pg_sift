//! Safe Rust driver for generate_series non-emptiness/safety, unnullable FROM analysis,
//! and EXISTS-same-SRF checks (`src/agg/plan/cte_read_props.c`).

use crate::cte::body_driver::CAL_END_DAY;
use crate::cte::body_driver::CAL_MIN_DAY;
use crate::cte::body_driver::CAL_USECS_PER_DAY;
use crate::cte::props_series::CtePropsSeriesHost;
use crate::cte::props_series::eval_series_fn_driver;
use crate::pg_ast::{
    EC_ALLOW_EXPR_EQ, EC_LEVEL0_ONLY, PG_JOIN_ANTI, PG_JOIN_INNER, PG_JOIN_LEFT, PG_JOIN_RIGHT,
    PG_JOIN_SEMI, PG_NODE_FROM_EXPR, PG_NODE_JOIN_EXPR, PG_NODE_QUERY, PG_NODE_RANGE_TBL_REF,
    PG_NODE_SUBLINK, PG_NODE_VAR, PG_Q_HAS_AGGS, PG_Q_HAS_CTES, PG_Q_HAS_DISTINCT,
    PG_Q_HAS_GROUP_CLAUSE, PG_Q_HAS_GSETS, PG_Q_HAS_HAVING, PG_Q_HAS_LIMIT, PG_Q_HAS_MOD_CTE,
    PG_Q_HAS_OFFSET, PG_Q_HAS_ROW_SEC, PG_Q_HAS_ROWMARKS, PG_Q_HAS_SETOPS, PG_Q_HAS_SORT,
    PG_Q_HAS_SRFS, PG_Q_HAS_WINDOW, PG_Q_SELECT, PG_RTE_FUNCTION, PG_RTE_JOIN, PG_RTE_SEC_QUALS,
    PG_RTE_SUBQUERY, PG_RTE_VALUES, PgAstRead, PgJoinInfo, PgPtr, list_ptrs, rte_at,
};

/// `SiftCteSpineProof` values matching `src/agg/expr/pg.h`.
pub const SPINE_NONEMPTY: u8 = 0;
pub(crate) const SPINE_DISTINCT: u8 = 1;
pub(crate) const SPINE_NONCONSTANT: u8 = 2;

/// Checks whether a `date_trunc` unit string is year or finer (ASCII case-insensitive).
pub fn is_trunc_unit_year_or_finer(unit: &str) -> bool {
    const UNITS: [&str; 20] = [
        "microsecond",
        "microseconds",
        "millisecond",
        "milliseconds",
        "second",
        "seconds",
        "minute",
        "minutes",
        "hour",
        "hours",
        "day",
        "days",
        "week",
        "weeks",
        "month",
        "months",
        "quarter",
        "quarters",
        "year",
        "years",
    ];
    UNITS.iter().any(|u| unit.eq_ignore_ascii_case(u))
}

/// Computes conservative day-span upper bound for a PG `Interval` `(month, day, time_usec)`.
pub fn interval_max_days(month: i32, day: i32, time_usec: i64) -> Option<i64> {
    const MAX_MONTHS: i32 = 12_000;
    const MAX_DAYS: i32 = 400_000;
    const MAX_TIME: i64 = (MAX_DAYS as i64) * CAL_USECS_PER_DAY;
    if !(-MAX_MONTHS..=MAX_MONTHS).contains(&month)
        || !(-MAX_DAYS..=MAX_DAYS).contains(&day)
        || !(-MAX_TIME..=MAX_TIME).contains(&time_usec)
    {
        return None;
    }
    let am = i64::from(month).abs();
    let ad = i64::from(day).abs();
    let au = time_usec.abs();
    Some(am * 31 + ad + au / CAL_USECS_PER_DAY + 2)
}

/// Evaluates `generate_series(a, b[, s])` integer const non-emptiness and multi-row flag.
/// Returns `(nonempty, multi, clean_empty)`.
pub fn int_series_eval(a: i64, b: i64, s: i64) -> (bool, bool, bool) {
    if s == 0 {
        return (false, false, false);
    }
    let empty = if s > 0 { a > b } else { a < b };
    if empty {
        return (false, false, true);
    }
    let multi = if s > 0 {
        (b as u64).wrapping_sub(a as u64) >= (s as u64)
    } else {
        (a as u64).wrapping_sub(b as u64) >= (0u64).wrapping_sub(s as u64)
    };
    (true, multi, false)
}

/// Output of evaluating `generate_series` arguments.
#[derive(Copy, Clone, Debug, Default)]
pub struct SeriesEvalResult {
    pub ok: bool,
    pub has_date_bounds: bool,
    pub lo_d: i32,
    pub hi_d: i32,
    pub multi: bool,
    pub c0: PgPtr,
    pub c1: PgPtr,
    pub clean_empty: bool,
}

/// Decoded step for `series_expr_safe`.
#[derive(Copy, Clone, Debug, Default)]
pub struct SeriesSafeStep {
    /// 0=check_const_free_quiet, 1=ok_const, 2=var, 3=recurse_one(child),
    /// 4=date_interval(darg, iv_null, iv_month, iv_day, iv_time)
    pub kind: u8,
    pub child: PgPtr,
    pub iv_null: bool,
    pub iv_month: i32,
    pub iv_day: i32,
    pub iv_time: i64,
}

/// Host callbacks required by `cte_props_driver`.
pub trait CtePropsHost: CtePropsSeriesHost {
    fn resolve_values_rtes(&mut self, q: PgPtr, outer: PgPtr) -> Result<PgPtr, Self::Error>;
    fn rte_values_lists(&self, rte: PgPtr) -> PgPtr;
    fn rtf_funcexpr(&self, rtf: PgPtr) -> PgPtr;
    fn subst_series_expr(
        &mut self,
        expr: PgPtr,
        varno: u32,
        keep_varno: u32,
        fn_varno: u32,
        fn_ptr: PgPtr,
        fn_val: PgPtr,
        row: PgPtr,
    ) -> Result<Option<PgPtr>, Self::Error>;
    fn fold_spine_expr(&mut self, expr: PgPtr) -> Result<Option<PgPtr>, Self::Error>;
    fn fold_values_expr(&mut self, expr: PgPtr) -> Result<Option<PgPtr>, Self::Error>;
    fn contain_var_clause(&mut self, expr: PgPtr) -> Result<bool, Self::Error>;
    fn unwrap_series_tracked_col(&self, tlist: PgPtr, att: i16) -> PgPtr;
    fn series_column_ref(
        &mut self,
        rq: PgPtr,
        r1: u32,
        r2: u32,
        values_lists: PgPtr,
        tracked: PgPtr,
    ) -> Result<bool, Self::Error>;
    fn series_multi_ok(
        &mut self,
        rq: PgPtr,
        values_lists: PgPtr,
        r1: u32,
        r2: u32,
        rtf: PgPtr,
        tracked: PgPtr,
    ) -> Result<bool, Self::Error>;
    fn series_safe_step(&mut self, expr: PgPtr) -> Result<SeriesSafeStep, Self::Error>;
    fn expr_const_free_quiet(&mut self, expr: PgPtr) -> Result<bool, Self::Error>;
    fn tle_expr(&self, te: PgPtr) -> PgPtr;
    fn exists_sublink_query(&self, c: PgPtr) -> PgPtr;
    fn quals_ec_safe_seen(
        &mut self,
        quals: PgPtr,
        flags: u8,
        seen: &mut Vec<PgPtr>,
    ) -> Result<bool, Self::Error>;
    fn and_clauses(&mut self, quals: PgPtr) -> Result<Vec<PgPtr>, Self::Error>;
    fn qual_is_strict_or_nulltest(&mut self, qual: PgPtr) -> Result<bool, Self::Error>;
    fn pull_vars(&mut self, expr: PgPtr) -> Result<Vec<PgPtr>, Self::Error>;
    fn remap_seen_lhs_step(
        &mut self,
        prev: PgPtr,
        cur_rti: u32,
        sub_tlist: PgPtr,
        depth: i32,
    ) -> Result<Option<(PgPtr, bool)>, Self::Error>;
    fn match_srf_rte(
        &mut self,
        body: PgPtr,
        reader_varno: u32,
        fn_rte: PgPtr,
        depth: i32,
        er: PgPtr,
        er_depth: i32,
        tvars: PgPtr,
    ) -> Result<bool, Self::Error>;
    fn exists_body_quiet_without_srf(
        &mut self,
        parents: PgPtr,
        body: PgPtr,
        sq: PgPtr,
        path_rtis: &[u32],
        safe_queries: PgPtr,
    ) -> Result<bool, Self::Error>;
}

struct SeriesRelUnpack {
    rq: PgPtr,
    r1: u32,
    r2: u32,
    values_lists: PgPtr,
    rtf: PgPtr,
}

fn series_query_jointree<H: CtePropsHost>(h: &H, q: PgPtr) -> Option<PgJoinInfo> {
    let qi = h.query_info(q);
    const BAD: u32 = PG_Q_HAS_AGGS
        | PG_Q_HAS_GROUP_CLAUSE
        | PG_Q_HAS_GSETS
        | PG_Q_HAS_HAVING
        | PG_Q_HAS_WINDOW
        | PG_Q_HAS_SRFS;
    if (qi.flags & BAD) != 0 || qi.jointree.is_null() {
        return None;
    }
    Some(h.join_info(qi.jointree))
}

fn series_rel_unpack<H: CtePropsHost>(
    h: &mut H,
    q: PgPtr,
    outer_queries: PgPtr,
) -> Result<Option<SeriesRelUnpack>, H::Error> {
    let Some(fj) = series_query_jointree(h, q) else {
        return Ok(None);
    };
    let flen = h.list_len(fj.a);
    let (n1, n2) = if flen == 1 && h.node_kind(h.list_nth(fj.a, 0)) == PG_NODE_JOIN_EXPR {
        let j = h.join_info(h.list_nth(fj.a, 0));
        if j.jtype != PG_JOIN_INNER || !j.quals.is_null() {
            return Ok(None);
        }
        (j.a, j.b)
    } else if flen == 2 {
        (h.list_nth(fj.a, 0), h.list_nth(fj.a, 1))
    } else {
        return Ok(None);
    };
    let j1 = h.join_info(n1);
    let j2 = h.join_info(n2);
    if j1.kind != PG_NODE_RANGE_TBL_REF
        || j2.kind != PG_NODE_RANGE_TBL_REF
        || j1.rti <= 0
        || j2.rti <= 0
    {
        return Ok(None);
    }
    let rq = h.resolve_values_rtes(q, outer_queries)?;
    let rqi = h.query_info(rq);
    if rqi.jointree.is_null() || !h.join_info(rqi.jointree).quals.is_null() {
        return Ok(None);
    }
    let (mut r1, mut r2) = (j1.rti as u32, j2.rti as u32);
    let (Some(mut rte1), Some(mut rte2)) = (rte_at(h, rq, r1), rte_at(h, rq, r2)) else {
        return Ok(None);
    };
    if h.rte_info(rte1).kind != PG_RTE_VALUES || h.rte_values_lists(rte1).is_null() {
        core::mem::swap(&mut rte1, &mut rte2);
        core::mem::swap(&mut r1, &mut r2);
    }
    let ri1 = h.rte_info(rte1);
    let ri2 = h.rte_info(rte2);
    let vl = h.rte_values_lists(rte1);
    if ri1.kind != PG_RTE_VALUES
        || vl.is_null()
        || ri2.kind != PG_RTE_FUNCTION
        || h.list_len(ri2.aux) != 1
        || h.contain_volatile(ri2.aux)?
    {
        return Ok(None);
    }
    Ok(Some(SeriesRelUnpack {
        rq,
        r1,
        r2,
        values_lists: vl,
        rtf: h.list_nth(ri2.aux, 0),
    }))
}

fn series_single_fn_unpack<H: CtePropsHost>(
    h: &mut H,
    q: PgPtr,
) -> Result<Option<(u32, PgPtr)>, H::Error> {
    let Some(fj) = series_query_jointree(h, q) else {
        return Ok(None);
    };
    if !fj.quals.is_null() || h.list_len(fj.a) != 1 {
        return Ok(None);
    }
    let first = h.join_info(h.list_nth(fj.a, 0));
    if first.kind != PG_NODE_RANGE_TBL_REF || first.rti <= 0 {
        return Ok(None);
    }
    let r2 = first.rti as u32;
    let Some(rte) = rte_at(h, q, r2) else {
        return Ok(None);
    };
    let ri = h.rte_info(rte);
    if ri.kind != PG_RTE_FUNCTION || h.list_len(ri.aux) != 1 || h.contain_volatile(ri.aux)? {
        return Ok(None);
    }
    Ok(Some((r2, h.list_nth(ri.aux, 0))))
}

/// Public entry for `sift_cte_series_eval_fn`.
#[allow(clippy::too_many_arguments)]
pub fn run_series_eval_fn<H: CtePropsHost>(
    h: &mut H,
    fn_expr: PgPtr,
    rti: u32,
    row: PgPtr,
    fn_varno: u32,
    fn_ptr: PgPtr,
    fn_val: PgPtr,
    want_c0: bool,
    want_c1: bool,
    want_multi: bool,
    want_expr_only: bool,
) -> Result<(SeriesEvalResult, PgPtr), H::Error> {
    let Some(sub) = h.subst_series_expr(fn_expr, rti, 0, fn_varno, fn_ptr, fn_val, row)? else {
        return Ok((SeriesEvalResult::default(), PgPtr::default()));
    };
    if want_expr_only {
        return match h.fold_spine_expr(sub)? {
            Some(folded) => Ok((
                SeriesEvalResult {
                    ok: true,
                    ..SeriesEvalResult::default()
                },
                folded,
            )),
            None => Ok((SeriesEvalResult::default(), PgPtr::default())),
        };
    }
    let res = eval_series_fn_driver(h, sub, want_c0, want_c1, want_multi)?;
    Ok((res, PgPtr::default()))
}

/// Public entry for `sift_cte_func_series_nonempty`.
pub fn run_func_series_nonempty<H: CtePropsHost>(h: &mut H, rtf: PgPtr) -> Result<bool, H::Error> {
    if rtf.is_null() {
        return Ok(false);
    }
    let fe = h.rtf_funcexpr(rtf);
    Ok(eval_series_fn_driver(h, fe, false, false, false)?.ok)
}

/// Public entry for `sift_cte_series_nonempty_ex`.
pub fn run_series_nonempty_ex<H: CtePropsHost>(
    h: &mut H,
    q: PgPtr,
    outer_queries: PgPtr,
    proof: u8,
    tracked: PgPtr,
) -> Result<bool, H::Error> {
    let Some(u) = series_rel_unpack(h, q, outer_queries)? else {
        let Some((r2, rtf)) = series_single_fn_unpack(h, q)? else {
            return Ok(false);
        };
        let fe = h.rtf_funcexpr(rtf);
        let res = eval_series_fn_driver(h, fe, false, false, true)?;
        if !res.ok {
            return Ok(false);
        }
        if proof == SPINE_NONEMPTY {
            return Ok(true);
        }
        if proof == SPINE_NONCONSTANT && res.multi && !h.bms_empty(tracked) {
            let tlist = h.query_info(q).tlist;
            for att in h.bms_members(tracked) {
                let e = h.unwrap_series_tracked_col(tlist, att as i16);
                if e.is_null() || h.node_kind(e) != PG_NODE_VAR {
                    return Ok(false);
                }
                let v = h.var_info(e);
                if v.levelsup != 0 || v.varno != r2 || v.varattno != 1 {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        return Ok(false);
    };
    if proof == SPINE_DISTINCT
        || (proof == SPINE_NONCONSTANT
            && !h.series_column_ref(u.rq, u.r1, u.r2, u.values_lists, tracked)?)
    {
        return h.series_multi_ok(u.rq, u.values_lists, u.r1, u.r2, u.rtf, tracked);
    }
    let fexpr = h.rtf_funcexpr(u.rtf);
    for row in list_ptrs(h, u.values_lists) {
        if let Some(sub) =
            h.subst_series_expr(fexpr, u.r1, 0, 0, PgPtr::default(), PgPtr::default(), row)?
            && eval_series_fn_driver(h, sub, false, false, false)?.ok
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn series_expr_safe<H: CtePropsHost>(
    h: &mut H,
    n: PgPtr,
    r2: u32,
    lo_d: i32,
    hi_d: i32,
) -> Result<bool, H::Error> {
    if n.is_null() {
        return Ok(true);
    }
    h.check_stack_and_int()?;
    let step = h.series_safe_step(n)?;
    match step.kind {
        1 => Ok(true),
        2 => {
            let v = h.var_info(n);
            Ok(v.levelsup == 0 && v.varno == r2 && v.varattno == 1)
        }
        3 => series_expr_safe(h, step.child, r2, lo_d, hi_d),
        4 => {
            if step.iv_null {
                return Ok(true);
            }
            let Some(days) = interval_max_days(step.iv_month, step.iv_day, step.iv_time) else {
                return Ok(false);
            };
            let min_d = CAL_MIN_DAY + 2;
            let max_d = CAL_END_DAY - 2;
            Ok(i64::from(lo_d) - (days + 368) >= min_d
                && i64::from(hi_d) + days <= max_d
                && series_expr_safe(h, step.child, r2, lo_d, hi_d)?)
        }
        _ => h.expr_const_free_quiet(n),
    }
}

/// Public entry for `sift_cte_series_query_safe`.
pub fn run_series_query_safe<H: CtePropsHost>(
    h: &mut H,
    q: PgPtr,
    outer_queries: PgPtr,
) -> Result<bool, H::Error> {
    let qi = h.query_info(q);
    const BAD: u32 =
        PG_Q_HAS_SETOPS | PG_Q_HAS_LIMIT | PG_Q_HAS_OFFSET | PG_Q_HAS_SORT | PG_Q_HAS_DISTINCT;
    if (qi.flags & BAD) != 0 {
        return Ok(false);
    }
    let Some(u) = series_rel_unpack(h, q, outer_queries)? else {
        let Some((r2, rtf)) = series_single_fn_unpack(h, q)? else {
            return Ok(false);
        };
        let fe = h.rtf_funcexpr(rtf);
        let res = eval_series_fn_driver(h, fe, false, false, false)?;
        if !res.ok || !res.has_date_bounds {
            return Ok(false);
        }
        for te in list_ptrs(h, qi.tlist) {
            let raw = h.tle_expr(te);
            let folded = if h.contain_var_clause(raw)? {
                h.fold_spine_expr(raw)?
            } else {
                h.fold_values_expr(raw)?
            };
            let Some(e) = folded else {
                return Ok(false);
            };
            if !series_expr_safe(h, e, r2, res.lo_d, res.hi_d)? {
                return Ok(false);
            }
        }
        return Ok(true);
    };
    let fexpr = h.rtf_funcexpr(u.rtf);
    let tlist = list_ptrs(h, h.query_info(u.rq).tlist);
    for row in list_ptrs(h, u.values_lists) {
        let Some(sub) =
            h.subst_series_expr(fexpr, u.r1, 0, 0, PgPtr::default(), PgPtr::default(), row)?
        else {
            return Ok(false);
        };
        let res = eval_series_fn_driver(h, sub, false, false, false)?;
        if !res.ok || !res.has_date_bounds {
            return Ok(false);
        }
        for &te in &tlist {
            let Some(se) = h.subst_series_expr(
                h.tle_expr(te),
                u.r1,
                u.r2,
                0,
                PgPtr::default(),
                PgPtr::default(),
                row,
            )?
            else {
                return Ok(false);
            };
            let folded = if h.contain_var_clause(se)? {
                h.fold_spine_expr(se)?
            } else {
                h.fold_values_expr(se)?
            };
            let Some(e) = folded else {
                return Ok(false);
            };
            if !series_expr_safe(h, e, u.r2, res.lo_d, res.hi_d)? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Public entry for `sift_cte_rel_unnullable_in_from`.
pub fn run_rel_unnullable_in_from<H: PgAstRead + ?Sized>(h: &H, n: PgPtr, rti: u32) -> bool {
    if n.is_null() {
        return false;
    }
    let ji = h.join_info(n);
    if ji.kind == PG_NODE_RANGE_TBL_REF {
        return ji.rti == rti as i32;
    }
    if ji.kind == PG_NODE_FROM_EXPR {
        return (0..h.list_len(ji.a))
            .any(|i| run_rel_unnullable_in_from(h, h.list_nth(ji.a, i), rti));
    }
    if ji.kind == PG_NODE_JOIN_EXPR {
        return match ji.jtype {
            PG_JOIN_INNER => {
                run_rel_unnullable_in_from(h, ji.a, rti) || run_rel_unnullable_in_from(h, ji.b, rti)
            }
            PG_JOIN_LEFT | PG_JOIN_SEMI | PG_JOIN_ANTI => run_rel_unnullable_in_from(h, ji.a, rti),
            PG_JOIN_RIGHT => run_rel_unnullable_in_from(h, ji.b, rti),
            _ => false,
        };
    }
    false
}

/// Public entry for `sift_cte_exists_same_srf`.
#[allow(clippy::too_many_arguments)]
pub fn run_exists_same_srf<H: CtePropsHost>(
    h: &mut H,
    parents_top_first: PgPtr,
    body: PgPtr,
    c: PgPtr,
    reader_varno: u32,
    fn_rte: PgPtr,
    depth: i32,
    tvars: PgPtr,
    safe_queries: PgPtr,
) -> Result<bool, H::Error> {
    if h.node_kind(c) != PG_NODE_SUBLINK || h.bms_empty(tvars) {
        return Ok(false);
    }
    let sq = h.exists_sublink_query(c);
    if sq.is_null() || h.node_kind(sq) != PG_NODE_QUERY {
        return Ok(false);
    }
    let bqi = h.query_info(body);
    for r in h.bms_members(tvars) {
        let Some(rte) = rte_at(h, body, r) else {
            return Ok(false);
        };
        if h.rte_info(rte).kind == PG_RTE_JOIN || !run_rel_unnullable_in_from(h, bqi.jointree, r) {
            return Ok(false);
        }
    }
    let mut cur = sq;
    let mut er = PgPtr::default();
    let mut path_rtis = Vec::with_capacity(4);
    let mut seen_lhs = Vec::new();
    const SQ_BAD: u32 = PG_Q_HAS_MOD_CTE
        | PG_Q_HAS_ROW_SEC
        | PG_Q_HAS_SETOPS
        | PG_Q_HAS_LIMIT
        | PG_Q_HAS_OFFSET
        | PG_Q_HAS_CTES
        | PG_Q_HAS_ROWMARKS
        | PG_Q_HAS_SRFS
        | PG_Q_HAS_WINDOW
        | PG_Q_HAS_AGGS
        | PG_Q_HAS_GROUP_CLAUSE
        | PG_Q_HAS_GSETS
        | PG_Q_HAS_HAVING
        | PG_Q_HAS_DISTINCT;

    for _hop in 0..4 {
        if cur.is_null() {
            return Ok(false);
        }
        let cqi = h.query_info(cur);
        if (cqi.flags & PG_Q_SELECT) == 0 || (cqi.flags & SQ_BAD) != 0 || cqi.jointree.is_null() {
            return Ok(false);
        }
        let cj = h.join_info(cqi.jointree);
        if h.list_len(cj.a) != 1
            || !h.quals_ec_safe_seen(cj.quals, EC_ALLOW_EXPR_EQ | EC_LEVEL0_ONLY, &mut seen_lhs)?
        {
            return Ok(false);
        }
        let mut n = h.list_nth(cj.a, 0);
        loop {
            let nj = h.join_info(n);
            if nj.kind != PG_NODE_JOIN_EXPR {
                break;
            }
            if nj.jtype != PG_JOIN_LEFT {
                return Ok(false);
            }
            n = nj.a;
        }
        let nj = h.join_info(n);
        if nj.kind != PG_NODE_RANGE_TBL_REF || nj.rti <= 0 {
            return Ok(false);
        }
        let rti = nj.rti as u32;
        let Some(rte) = rte_at(h, cur, rti) else {
            return Ok(false);
        };
        for qual in h.and_clauses(cj.quals)? {
            if h.qual_is_strict_or_nulltest(qual)? {
                for vp in h.pull_vars(qual)? {
                    let v = h.var_info(vp);
                    if v.levelsup == 0 && (v.varno != rti || v.varattno <= 0) {
                        return Ok(false);
                    }
                }
            }
        }
        path_rtis.push(rti);
        let ri = h.rte_info(rte);
        if ri.kind == PG_RTE_FUNCTION {
            er = rte;
            break;
        }
        if ri.kind != PG_RTE_SUBQUERY || ri.subquery.is_null() || (ri.flags & PG_RTE_SEC_QUALS) != 0
        {
            return Ok(false);
        }
        let sub_tlist = h.query_info(ri.subquery).tlist;
        let mut next_seen = Vec::new();
        let mut other_seen = Vec::new();
        for &prev in &seen_lhs {
            let Some((folded, is_other)) =
                h.remap_seen_lhs_step(prev, rti, sub_tlist, (path_rtis.len() + 1) as i32)?
            else {
                return Ok(false);
            };
            for &ex in next_seen.iter().chain(other_seen.iter()) {
                if h.equal(ex, folded)? {
                    return Ok(false);
                }
            }
            if is_other {
                other_seen.push(folded);
            } else {
                next_seen.push(folded);
            }
        }
        seen_lhs = next_seen;
        cur = ri.subquery;
    }
    if er.is_null()
        || !h.match_srf_rte(
            body,
            reader_varno,
            fn_rte,
            depth,
            er,
            path_rtis.len() as i32,
            tvars,
        )?
    {
        return Ok(false);
    }
    h.exists_body_quiet_without_srf(parents_top_first, body, sq, &path_rtis, safe_queries)
}
