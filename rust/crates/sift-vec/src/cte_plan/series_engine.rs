//! Full safe-Rust engine for `src/agg/plan/cte_read_series.c` built on
//! [`PgAstHost`] (`#![forbid(unsafe_code)]`).

use sift_plan_ir::query::records::Handle;

use sift_plan_ir::query::reader::{ExprReader, NodeReader};

use crate::cte_plan::left_engine::run_rte_subquery;
use crate::cte_plan::pg::{
    PgAstExt, PgAstHost, RF_HAS_SEC, RF_LATERAL, RF_SEC_BARRIER, RK_VALUES, TAG_CONST, TAG_FUNC, TAG_LIST, TAG_VAR,
};
use crate::cte_plan::series::{
    ValuesInspectFinishArgs, eval_series_cmp_multi, eval_series_int, eval_series_numeric_p1, eval_series_ts_p1,
    series_distinct_vals_ok, simple_values_query_ok, values_inspect_finish,
};

/// The outcome of evaluating a series call for one VALUES row.
#[derive(Clone, Copy, Debug, Default)]
pub struct SeriesEval<N> {
    pub ok: bool,
    pub multi: bool,
    pub first: N,
    pub second: N,
    /// The call yields no row and cannot raise.
    pub clean_empty: bool,
}

/// The parts of a time series step.
#[derive(Clone, Copy, Debug, Default)]
pub struct SeriesInterval {
    pub not_finite: bool,
    pub month: i32,
    pub day: i32,
    pub step_sign: i32,
    pub time: i64,
}

/// Expression evaluation the VALUES and series proofs need from the host.
pub trait SeriesExt: PgAstHost {
    /// `(count, call, unsupported)` of the set-returning calls under `expr`.
    fn find_srf(&self, expr: Self::Node) -> Result<(u32, Self::Node, bool), Self::Error>;
    /// `expr` with the columns of relation `rti` taken from `row`, if every reference can be.
    fn substitute_row(&self, expr: Self::Node, row: Self::Node, rti: i32) -> Result<Option<Self::Node>, Self::Error>;
    fn replace_node(&self, expr: Self::Node, old: Self::Node, new: Self::Node) -> Result<Self::Node, Self::Error>;
    fn fold_values(&self, expr: Self::Node) -> Result<Option<Self::Node>, Self::Error>;
    fn case_test(&self, call: Self::Node) -> Result<Self::Node, Self::Error>;
    fn series_kind(&self, funcid: u32) -> Result<u64, Self::Error>;
    /// `(not_finite, step_sign, bounds_order)` of a numeric series.
    fn numeric_series(
        &self,
        start: Self::Node,
        stop: Self::Node,
        step: Self::Node,
    ) -> Result<(bool, i32, i32), Self::Error>;
    fn time_series(&self, start: Self::Node, stop: Self::Node, step: Self::Node)
    -> Result<SeriesInterval, Self::Error>;
    /// The order of the second value against the stop, and that value.
    fn numeric_second(
        &self,
        start: Self::Node,
        stop: Self::Node,
        step: Self::Node,
        need_multi: bool,
    ) -> Result<Option<(i32, Self::Node)>, Self::Error>;
    fn time_second(
        &self,
        start: Self::Node,
        stop: Self::Node,
        step: Self::Node,
        need_multi: bool,
        without_zone: bool,
    ) -> Result<Option<(i32, Self::Node)>, Self::Error>;
    fn int_const(&self, typid: u32, value: i64, int4: bool) -> Result<Self::Node, Self::Error>;
    fn fold_target(
        &self,
        target: Self::Node,
        rows: Self::Node,
        rti: i32,
        keep_varno: i32,
    ) -> Result<Option<Self::Node>, Self::Error>;
    fn eval_series(
        &self,
        call: Self::Node,
        row: Self::Node,
        rti: i32,
        sample: bool,
    ) -> Result<SeriesEval<Self::Node>, Self::Error>;
    fn eval_series_at(
        &self,
        expr: Self::Node,
        row: Self::Node,
        rti: i32,
        fn_varno: i32,
        call: Self::Node,
        value: Self::Node,
    ) -> Result<Option<Self::Node>, Self::Error>;
    fn date_timestamp_fn(&self, funcid: u32) -> Result<bool, Self::Error>;
}

fn add_distinct_const<H: PgAstHost>(h: &mut H, vals: &mut Vec<H::Node>, folded: H::Node) -> Result<(), H::Error> {
    if folded.is_null() || h.tag(folded)? != TAG_CONST || h.ast().const_fields(folded)?.is_null {
        return Ok(());
    }
    for &prev in vals.iter() {
        if h.ast().equal(prev, folded)? {
            return Ok(());
        }
    }
    vals.push(folded);
    Ok(())
}

/// Safe-Rust implementation of `simple_values_query(q, allow_srfs)`.
pub(crate) fn run_simple_values_query<H: PgAstHost>(h: &mut H, q: H::Node, allow_srfs: bool) -> Result<bool, H::Error> {
    if q.is_null() {
        return Ok(false);
    }
    let qi = h.qinfo(q)?;
    let bad = h.ast().volatile(qi.tlist)? || h.ast().replaces(qi.tlist)? || h.ast().outer_ref(qi.tlist)?;
    Ok(simple_values_query_ok(qi.flags, allow_srfs, bad))
}

/// Safe-Rust implementation of `eval_series_row`.
///
/// Returns `(ok, nonempty, raises, multi, first, second)`.
#[allow(clippy::type_complexity)]
pub(crate) fn run_eval_series_row<H: SeriesExt>(
    h: &mut H,
    funcid: u32,
    args: H::Node,
    need_multi: bool,
) -> Result<(bool, bool, bool, bool, H::Node, H::Node), H::Error> {
    let none = H::Node::default();
    let na = h.list_len(args)?;
    if !(2..=3).contains(&na) {
        return Ok((false, false, true, false, none, none));
    }
    for item in h.list_items(args)? {
        if h.tag(item)? != TAG_CONST {
            return Ok((false, false, true, false, none, none));
        }
    }
    let c0 = h.list_nth(args, 0)?;
    let c1 = h.list_nth(args, 1)?;
    let c2 = if na == 3 { h.list_nth(args, 2)? } else { none };
    let f0 = h.ast().const_fields(c0)?;
    let f1 = h.ast().const_fields(c1)?;
    let f2 = if c2.is_null() { Default::default() } else { h.ast().const_fields(c2)? };
    if f0.is_null || f1.is_null || (!c2.is_null() && f2.is_null) {
        return Ok((true, false, false, false, none, none));
    }
    let kind = h.series_kind(funcid)?;
    let nonemp;
    let mut multi = false;
    let mut second = none;
    match kind {
        1 | 2 => {
            let is_i4 = kind == 1;
            let start = if is_i4 { f0.datum as i32 as i64 } else { f0.datum as i64 };
            let stop = if is_i4 { f1.datum as i32 as i64 } else { f1.datum as i64 };
            let step = if c2.is_null() {
                1
            } else if is_i4 {
                f2.datum as i32 as i64
            } else {
                f2.datum as i64
            };
            let (ok, ne, mu, sec) = eval_series_int(start, stop, step);
            if !ok {
                return Ok((false, false, true, false, none, none));
            }
            nonemp = ne;
            multi = mu;
            if nonemp && need_multi && multi {
                second = h.int_const(f0.typid, sec, is_i4)?;
            }
        }
        3 => {
            let (not_finite, step_sign, order) = h.numeric_series(c0, c1, c2)?;
            let (ok, ne) = eval_series_numeric_p1(not_finite, step_sign, order);
            if !ok {
                return Ok((false, false, true, false, none, none));
            }
            nonemp = ne;
            if nonemp {
                let Some((next_order, next)) = h.numeric_second(c0, c1, c2, need_multi)? else {
                    return Ok((false, false, true, false, none, none));
                };
                if need_multi {
                    multi = eval_series_cmp_multi(step_sign, next_order);
                    if multi {
                        second = next;
                    }
                }
            }
        }
        4 | 5 => {
            let iv = h.time_series(c0, c1, c2)?;
            let (ok, ne) = eval_series_ts_p1(
                iv.not_finite,
                iv.month,
                iv.day,
                iv.time,
                iv.step_sign,
                f0.datum as i64,
                f1.datum as i64,
            );
            if !ok {
                return Ok((false, false, true, false, none, none));
            }
            nonemp = ne;
            if nonemp {
                let Some((next_order, next)) = h.time_second(c0, c1, c2, need_multi, kind == 4)? else {
                    return Ok((false, false, true, false, none, none));
                };
                if need_multi {
                    multi = eval_series_cmp_multi(iv.step_sign, next_order);
                    if multi {
                        second = next;
                    }
                }
            }
        }
        _ => return Ok((false, false, true, false, none, none)),
    }
    let first = if nonemp { c0 } else { none };
    Ok((true, nonemp, false, multi, first, second))
}

fn eval_values_targetlist<H: SeriesExt>(
    h: &mut H,
    q: H::Node,
    rti: i32,
    inner_rows: H::Node,
) -> Result<H::Node, H::Error> {
    let none = H::Node::default();
    let mut rows_out = none;
    let tl = h.qinfo(q)?.tlist;
    for row in h.list_items(inner_rows)? {
        let mut mrow = none;
        for te in h.list_items(tl)? {
            let tf = h.ast().target_fields(te)?;
            if tf.resjunk {
                continue;
            }
            let Some(substituted) = h.substitute_row(tf.expr, row, rti)? else {
                return Ok(none);
            };
            let Some(folded) = h.fold_values(substituted)? else {
                return Ok(none);
            };
            if h.ast().may_raise(folded)? {
                return Ok(none);
            }
            mrow = h.list_append(mrow, folded)?;
        }
        rows_out = h.list_append(rows_out, mrow)?;
    }
    Ok(rows_out)
}

/// Safe-Rust implementation of `sift_cte_resolve_rte_values_rows`.
pub fn run_resolve_rte_values_rows<H: SeriesExt>(
    h: &mut H,
    q: H::Node,
    rte: H::Node,
    outer_queries: &[H::Node],
    depth: i32,
) -> Result<H::Node, H::Error> {
    let none = H::Node::default();
    if depth >= 16 || q.is_null() || rte.is_null() {
        return Ok(none);
    }
    let ri = h.ast().rte_fields(rte)?;
    let rf = ri.flags;
    if (rf & (RF_HAS_SEC | RF_SEC_BARRIER | RF_LATERAL)) != 0 {
        return Ok(none);
    }
    if (rf & 0xF) == RK_VALUES {
        let vlists = ri.payload;
        if vlists.is_null() || h.ast().volatile(vlists)? || h.ast().replaces(vlists)? || h.ast().outer_ref(vlists)? {
            return Ok(none);
        }
        return Ok(vlists);
    }
    let rti = h.list_items(h.qinfo(q)?.rtable)?.iter().position(|&r| r == rte).map_or(0, |i| (i + 1) as i32);
    if rti < 1 {
        return Ok(none);
    }
    let mut stack = Vec::with_capacity(outer_queries.len() + 1);
    stack.push(q);
    stack.extend_from_slice(outer_queries);
    let Some((cq, sub_stack)) = run_rte_subquery(h, q, &stack, rti, false)? else {
        return Ok(none);
    };
    let sub_outer = if sub_stack.len() > 1 { &sub_stack[1..] } else { &[] };
    if !run_simple_values_query(h, cq, false)? {
        return Ok(none);
    }
    let cq2 = h.qinfo2(cq)?;
    if !cq2.sort.is_null() && h.ast().sorts_raise(cq)? {
        return Ok(none);
    }
    let cqi = h.qinfo(cq)?;
    let fl = h.ast().from_fields(cqi.jointree)?.list;
    let crti = h.ast().range_ref(h.list_nth(fl, 0)?)?;
    if crti < 1 || crti > h.list_len(cqi.rtable)? {
        return Ok(none);
    }
    let inner_rte = h.list_nth(cqi.rtable, crti - 1)?;
    let inner_rows = run_resolve_rte_values_rows(h, cq, inner_rte, sub_outer, depth + 1)?;
    if inner_rows.is_null() {
        return Ok(none);
    }
    eval_values_targetlist(h, cq, crti, inner_rows)
}

/// Safe-Rust implementation of `values_query_inspect`.
///
/// Returns `(nonempty, quiet, multi_ok)`.
pub fn run_values_query_inspect<H: SeriesExt>(
    h: &mut H,
    q: H::Node,
    outer_queries: &[H::Node],
    tracked_atts: &[i32],
    want_multi: bool,
    allow_series: bool,
) -> Result<(bool, bool, bool), H::Error> {
    if !run_simple_values_query(h, q, true)? {
        return Ok((false, false, false));
    }
    let none = H::Node::default();
    let qi = h.qinfo(q)?;
    let fl = h.ast().from_fields(qi.jointree)?.list;
    let rti = h.ast().range_ref(h.list_nth(fl, 0)?)?;
    if rti < 1 || rti > h.list_len(qi.rtable)? {
        return Ok((false, false, false));
    }
    let rte = h.list_nth(qi.rtable, rti - 1)?;
    let values_rows = run_resolve_rte_values_rows(h, q, rte, outer_queries, 0)?;
    if values_rows.is_null() {
        return Ok((false, false, false));
    }
    let (srf_count, series_fn, srf_bad) = h.find_srf(qi.tlist)?;
    let has_target_srfs = (qi.flags & crate::cte_plan::QF_TARGET_SRFS) != 0;
    if srf_bad || (has_target_srfs && (srf_count != 1 || series_fn.is_null())) {
        return Ok((false, false, false));
    }
    let mut all_quiet = true;
    if !h.qinfo2(q)?.sort.is_null() && h.ast().sorts_raise(q)? {
        all_quiet = false;
    }
    let mut multi_ok = want_multi && !tracked_atts.is_empty();
    let ntracked = if multi_ok { tracked_atts.len() } else { 0 };
    let mut tes = Vec::with_capacity(ntracked);
    let mut is_srf = vec![0u8; ntracked];
    let mut vals: Vec<Vec<H::Node>> = vec![Vec::new(); ntracked];
    if multi_ok {
        for (idx, &att) in tracked_atts.iter().enumerate() {
            let te = h.ast().get_tle(qi.tlist, att as u64)?;
            let Some(folded) = h.fold_target(te, values_rows, rti, 0)? else {
                return Ok((false, false, false));
            };
            if !series_fn.is_null() {
                is_srf[idx] = u8::from(h.find_srf(folded)?.0 > 0);
            }
            tes.push(te);
        }
    }
    let mut any_nonempty = false;
    let mut total_emitted = 0i32;
    let series_ff = if series_fn.is_null() { Default::default() } else { h.ast().function_fields(series_fn)? };
    for row in h.list_items(values_rows)? {
        let mut row_nonempty = series_fn.is_null();
        let mut row_multi = false;
        let mut first = none;
        let mut second = none;
        if !series_fn.is_null() {
            let Some(args) = h.substitute_row(series_ff.args, row, rti)? else {
                return Ok((false, false, false));
            };
            if h.tag(args)? != TAG_LIST {
                return Ok((false, false, false));
            }
            let mut args_folded = none;
            for item in h.list_items(args)? {
                let Some(folded) = h.fold_values(item)? else {
                    return Ok((false, false, false));
                };
                args_folded = h.list_append(args_folded, folded)?;
            }
            let (ok, ne, raises, mu, fi, se) = run_eval_series_row(h, series_ff.funcid, args_folded, want_multi)?;
            if !ok || raises {
                return Ok((false, false, false));
            }
            row_nonempty = ne;
            row_multi = mu;
            first = fi;
            second = se;
            any_nonempty |= row_nonempty;
        }
        for te in h.list_items(qi.tlist)? {
            let expr = h.ast().target_fields(te)?.expr;
            let has_s = !series_fn.is_null() && h.find_srf(expr)?.0 > 0;
            if has_s {
                let ct = h.case_test(series_fn)?;
                let rep = h.replace_node(expr, series_fn, ct)?;
                match h.substitute_row(rep, row, rti)? {
                    Some(substituted) => match h.fold_spine(substituted)? {
                        Some(folded) if !h.ast().may_raise(folded)? => {}
                        _ => all_quiet = false,
                    },
                    None => all_quiet = false,
                }
            } else {
                let Some(substituted) = h.substitute_row(expr, row, rti)? else {
                    return Ok((false, false, false));
                };
                let Some(folded) = h.fold_values(substituted)? else {
                    return Ok((false, false, false));
                };
                if h.ast().may_raise(folded)? {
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
                let npass = if is_srf[i] != 0 && row_multi && !second.is_null() { 2 } else { 1 };
                for pass in 0..npass {
                    let mut expr = h.ast().target_fields(tes[i])?.expr;
                    if is_srf[i] != 0 {
                        let repl = if pass == 0 { first } else { second };
                        if repl.is_null() {
                            multi_ok = false;
                            break;
                        }
                        expr = h.replace_node(expr, series_fn, repl)?;
                    }
                    let folded = match h.substitute_row(expr, row, rti)? {
                        Some(substituted) => h.fold_values(substituted)?,
                        None => None,
                    };
                    match folded {
                        Some(folded) if !h.ast().may_raise(folded)? => add_distinct_const(h, &mut vals[i], folded)?,
                        _ => {
                            multi_ok = false;
                            break;
                        }
                    }
                }
            }
        }
    }
    let counts: Vec<i32> = vals.iter().map(|v| v.len() as i32).collect();
    Ok(values_inspect_finish(ValuesInspectFinishArgs {
        has_series: !series_fn.is_null(),
        any_nonempty,
        all_quiet,
        multi_ok,
        allow_series,
        total_emitted,
        counts: &counts,
        is_srf: &is_srf,
    }))
}

#[allow(clippy::type_complexity)]
fn fold_target_and_check_ref<H: SeriesExt>(
    h: &mut H,
    tl: H::Node,
    att: i32,
    values_lists: H::Node,
    rti: i32,
    fn_varno: i32,
) -> Result<Option<(H::Node, H::Node, bool)>, H::Error> {
    let te = h.ast().get_tle(tl, att as u64)?;
    let Some(folded) = h.fold_target(te, values_lists, rti, fn_varno)? else {
        return Ok(None);
    };
    let refs = h.ast().pull_varnos(folded)?;
    let has_fn = fn_varno != 0 && h.bms_has(refs, fn_varno)?;
    h.bms_free(refs)?;
    Ok(Some((te, folded, has_fn)))
}

/// Safe-Rust implementation of `sift_cte_series_column_ref`.
pub fn run_series_column_ref<H: SeriesExt>(
    h: &mut H,
    q: H::Node,
    r1: i32,
    r2: i32,
    values_lists: H::Node,
    tracked: &[i32],
) -> Result<bool, H::Error> {
    if tracked.len() != 1 {
        return Ok(false);
    }
    let tl = h.qinfo(q)?.tlist;
    Ok(fold_target_and_check_ref(h, tl, tracked[0], values_lists, r1, r2)?.is_some_and(|x| x.2))
}

fn nonnull_series_col<H: SeriesExt>(h: &mut H, mut n: H::Node, rti: i32) -> Result<bool, H::Error> {
    if h.tag(n)? == TAG_FUNC {
        let ff = h.ast().function_fields(n)?;
        if h.date_timestamp_fn(ff.funcid)? {
            n = h.list_nth(ff.args, 0)?;
        }
    }
    if h.tag(n)? != TAG_VAR {
        return Ok(false);
    }
    let vf = h.ast().var_fields(n)?;
    Ok(vf.varno as i32 == rti && vf.attno == 1 && vf.levelsup == 0)
}

/// Safe-Rust implementation of `sift_cte_series_multi_ok`.
pub fn run_series_multi_ok<H: SeriesExt>(
    h: &mut H,
    rq: H::Node,
    values_lists: H::Node,
    rti: i32,
    fn_varno: i32,
    fn_expr: H::Node,
    rtf: H::Node,
    tracked: &[i32],
) -> Result<bool, H::Error> {
    if tracked.is_empty() || values_lists.is_null() {
        return Ok(false);
    }
    let tl = h.qinfo(rq)?.tlist;
    if h.ast().volatile(values_lists)?
        || h.ast().replaces(values_lists)?
        || h.ast().outer_ref(values_lists)?
        || h.ast().volatile(tl)?
        || h.ast().replaces(tl)?
        || h.ast().outer_ref(tl)?
    {
        return Ok(false);
    }
    let ntracked = tracked.len();
    let mut tes = Vec::with_capacity(ntracked);
    let mut is_srf = vec![0u8; ntracked];
    let mut nonnull = vec![0u8; ntracked];
    let mut vals: Vec<Vec<H::Node>> = vec![Vec::new(); ntracked];
    let mut needs_sample = false;
    let mut value_column = false;
    for (idx, &att) in tracked.iter().enumerate() {
        let Some((te, folded, srf)) = fold_target_and_check_ref(h, tl, att, values_lists, rti, fn_varno)? else {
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
    let eval_target = if fn_expr.is_null() { h.ast().range_function(rtf)? } else { fn_expr };
    let mut total = 0i32;
    for row in h.list_items(values_lists)? {
        let er = h.eval_series(eval_target, row, rti, needs_sample)?;
        if !er.ok {
            if er.clean_empty {
                continue;
            }
            return Ok(false);
        }
        total += if er.multi { 2 } else { 1 };
        for i in 0..ntracked {
            if nonnull[i] != 0 {
                continue;
            }
            let npass = if is_srf[i] != 0 && er.multi && !er.second.is_null() { 2 } else { 1 };
            let texpr = h.ast().target_fields(tes[i])?.expr;
            for pass in 0..npass {
                let cval = if pass == 0 { er.first } else { er.second };
                let Some(at) = h.eval_series_at(texpr, row, rti, fn_varno, fn_expr, cval)? else {
                    return Ok(false);
                };
                let Some(folded) = h.fold_values(at)? else {
                    return Ok(false);
                };
                add_distinct_const(h, &mut vals[i], folded)?;
            }
        }
    }
    let counts: Vec<i32> = vals.iter().map(|v| v.len() as i32).collect();
    Ok(total >= 2 && series_distinct_vals_ok(&counts, &is_srf, &nonnull))
}
