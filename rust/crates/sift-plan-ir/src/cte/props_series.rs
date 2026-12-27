//! Safe Rust driver for `generate_series` argument non-emptiness, date-bound,
//! and multi-row evaluation (`src/agg/plan/cte_read_props.c`).

use crate::cte::body_driver::CAL_END_DAY;
use crate::cte::body_driver::CAL_MIN_DAY;
use crate::cte::props_driver::SeriesEvalResult;
use crate::cte::props_driver::int_series_eval;
use crate::cte::props_driver::interval_max_days;
use crate::pg_ast::{PgAstRead, PgPtr};

/// Folded `pg_catalog.generate_series` call arguments.
#[derive(Copy, Clone, Debug, Default)]
pub struct SeriesFnArgs {
    /// 0=other, 1=ts_ts_interval, 2=tstz_tstz_interval.
    pub fn_kind: u8,
    pub lo: PgPtr,
    pub hi: PgPtr,
    pub step: PgPtr,
}

/// Decoded `Const` argument for `generate_series`.
#[derive(Copy, Clone, Debug, Default)]
pub struct SeriesConstInfo {
    /// 0=not_const, 1=null, 2=int4, 3=int8, 4=ts, 5=tstz, 6=interval, 7=other_const.
    pub kind: u8,
    pub val: i64,
    pub ts_date: i32,
    pub iv_month: i32,
    pub iv_day: i32,
    pub iv_time: i64,
    pub iv_sign: i32,
    pub finite: bool,
}

/// Decoded `date_trunc(unit, date::timestamp[tz])` argument.
#[derive(Copy, Clone, Debug, Default)]
pub struct DateTruncArg {
    /// 0=none, 1=timestamp, 2=timestamptz.
    pub fn_kind: u8,
    pub unit: PgPtr,
    pub date_adt: i32,
}

/// Host callbacks required by `eval_series_fn_driver`.
pub trait CtePropsSeriesHost: PgAstRead {
    fn fold_gs_fn_args(&mut self, fexpr: PgPtr) -> Result<Option<SeriesFnArgs>, Self::Error>;
    fn const_series_info(&mut self, n: PgPtr) -> Result<SeriesConstInfo, Self::Error>;
    fn make_series_const(&mut self, kind: u8, val: i64) -> Result<PgPtr, Self::Error>;
    fn ts_pl_interval_safe(
        &mut self,
        is_tstz: bool,
        ts_const: PgPtr,
        step_const: PgPtr,
    ) -> Result<Option<i64>, Self::Error>;
    fn unwrap_date_trunc_arg(&mut self, n: PgPtr) -> Result<DateTruncArg, Self::Error>;
    fn eval_date_trunc_step(
        &mut self,
        fn_kind: u8,
        unit: PgPtr,
        d1_adt: i32,
        d2_adt: i32,
        step_const: PgPtr,
    ) -> Result<(i64, i64, i64), Self::Error>;
    fn calendar_endpoint(&mut self, n: PgPtr) -> Result<Option<(i64, i64)>, Self::Error>;
}

/// Evaluates `generate_series` arguments in safe Rust.
pub fn eval_series_fn_driver<H: CtePropsSeriesHost>(
    h: &mut H,
    fexpr: PgPtr,
    want_c0: bool,
    want_c1: bool,
    want_multi: bool,
) -> Result<SeriesEvalResult, H::Error> {
    let mut out = SeriesEvalResult::default();
    let Some(args) = h.fold_gs_fn_args(fexpr)? else {
        return Ok(out);
    };
    let clo = h.const_series_info(args.lo)?;
    let chi = h.const_series_info(args.hi)?;
    let cstep = if args.step.is_null() {
        SeriesConstInfo::default()
    } else {
        h.const_series_info(args.step)?
    };
    if clo.kind != 0 && chi.kind != 0 && (args.step.is_null() || cstep.kind != 0) {
        if clo.kind == 1 || chi.kind == 1 || (!args.step.is_null() && cstep.kind == 1) {
            out.clean_empty = true;
            return Ok(out);
        }
        if clo.kind != chi.kind {
            return Ok(out);
        }
        if (clo.kind == 2 && (args.step.is_null() || cstep.kind == 2))
            || (clo.kind == 3 && (args.step.is_null() || cstep.kind == 3))
        {
            let s = if args.step.is_null() { 1 } else { cstep.val };
            let (ok, multi, clean_empty) = int_series_eval(clo.val, chi.val, s);
            out.ok = ok;
            out.multi = multi;
            out.clean_empty = clean_empty;
            if ok {
                if want_c0 {
                    out.c0 = args.lo;
                }
                if want_c1 && multi {
                    let nxt = clo.val.wrapping_add(s);
                    out.c1 = h.make_series_const(clo.kind, nxt)?;
                }
            }
            return Ok(out);
        }
        if (clo.kind == 4 || clo.kind == 5) && !args.step.is_null() && cstep.kind == 6 {
            let mixed_sign = (cstep.iv_month > 0 || cstep.iv_day > 0 || cstep.iv_time > 0)
                && (cstep.iv_month < 0 || cstep.iv_day < 0 || cstep.iv_time < 0);
            let Some(days) = interval_max_days(cstep.iv_month, cstep.iv_day, cstep.iv_time) else {
                return Ok(out);
            };
            if cstep.iv_sign == 0 || !clo.finite || !chi.finite || !cstep.finite || mixed_sign {
                return Ok(out);
            }
            let cmp = clo.val.cmp(&chi.val);
            if (cstep.iv_sign > 0 && cmp.is_gt()) || (cstep.iv_sign < 0 && cmp.is_lt()) {
                out.clean_empty = true;
                return Ok(out);
            }
            let (lower, upper) = if cmp.is_le() {
                (clo.ts_date, chi.ts_date)
            } else {
                (chi.ts_date, clo.ts_date)
            };
            if i64::from(lower) - days < CAL_MIN_DAY || i64::from(upper) + days >= CAL_END_DAY {
                return Ok(out);
            }
            let margin = i32::from(clo.kind == 5);
            out.has_date_bounds = true;
            out.lo_d = lower - margin;
            out.hi_d = upper + margin;
            if want_c0 {
                out.c0 = args.lo;
            }
            if (want_multi || want_c1) && cstep.iv_sign > 0 {
                let Some(nxt) = h.ts_pl_interval_safe(clo.kind == 5, args.lo, args.step)? else {
                    return Ok(out);
                };
                out.multi = nxt <= chi.val;
                if want_c1 && out.multi {
                    out.c1 = h.make_series_const(clo.kind, nxt)?;
                }
            }
            out.ok = true;
            return Ok(out);
        }
        return Ok(out);
    }

    if !args.step.is_null() && cstep.kind == 6 {
        let Some(days) = interval_max_days(cstep.iv_month, cstep.iv_day, cstep.iv_time) else {
            return Ok(out);
        };
        let dt1 = h.unwrap_date_trunc_arg(args.lo)?;
        let dt2 = h.unwrap_date_trunc_arg(args.hi)?;
        if dt1.fn_kind != 0
            && dt1.fn_kind == dt2.fn_kind
            && cstep.iv_sign > 0
            && h.equal(dt1.unit, dt2.unit)?
        {
            let min_d = CAL_MIN_DAY + 368;
            let ts_end_d = CAL_END_DAY - 1;
            let (a, b) = (dt1.date_adt, dt2.date_adt);
            if i64::from(a) < min_d || a > b || i64::from(b) + days > ts_end_d {
                return Ok(out);
            }
            let (ts1, ts2, nxt) = h.eval_date_trunc_step(dt1.fn_kind, dt1.unit, a, b, args.step)?;
            let ts_kind = if dt1.fn_kind == 1 { 4 } else { 5 };
            out.has_date_bounds = true;
            out.lo_d = a;
            out.hi_d = b;
            out.multi = nxt <= ts2;
            if want_c0 {
                out.c0 = h.make_series_const(ts_kind, ts1)?;
            }
            if want_c1 && out.multi {
                out.c1 = h.make_series_const(ts_kind, nxt)?;
            }
            out.ok = true;
            return Ok(out);
        }
        if !want_c0
            && !want_c1
            && (args.fn_kind == 1 || args.fn_kind == 2)
            && cstep.finite
            && cstep.iv_month >= 0
            && cstep.iv_day >= 0
            && cstep.iv_time >= 0
            && cstep.iv_sign > 0
            && let Some((a_lo, a_hi)) = h.calendar_endpoint(args.lo)?
            && let Some((b_lo, b_hi)) = h.calendar_endpoint(args.hi)?
            && a_hi <= b_lo
            && b_hi + days < CAL_END_DAY
        {
            out.has_date_bounds = true;
            out.lo_d = a_lo as i32;
            out.hi_d = b_hi as i32;
            out.multi = a_hi + days <= b_lo;
            out.ok = true;
        }
    }
    Ok(out)
}
