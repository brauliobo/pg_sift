//! The values of date, timestamp and interval expressions.

use super::{Expr, Facts, Found, Item, MAX_NESTING, Values, compared, constant, containing_range, only_arg, stored};
use sift_abi::pg::{DATEOID, INTERVALOID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_agg_exec::bounds::{
    DATES, Range, TIMESTAMP_DATES, TIMESTAMPS, TRUNC_DAYS, Window, interval_days, is_far_from_ends, parse_iso_date,
    trunc_unit_days,
};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::exprs;
use sift_pg_sys::pg::{
    self as sys, F_DATE_TIMESTAMP, F_DATE_TIMESTAMPTZ, F_DATE_TRUNC_TEXT_TIMESTAMP, F_DATE_TRUNC_TEXT_TIMESTAMPTZ,
    F_DATE_TRUNC_TEXT_TIMESTAMPTZ_TEXT, F_DATERANGE_DATE_DATE, F_DATERANGE_DATE_DATE_TEXT, F_TIMESTAMP_DATE,
    F_TIMESTAMPTZ_DATE, SQLValueFunctionOp,
};

pub(super) const TO_DATE: [u32; 2] = [F_DATE_TIMESTAMP, F_DATE_TIMESTAMPTZ];
pub(super) const FROM_DATE: [u32; 2] = [F_TIMESTAMP_DATE, F_TIMESTAMPTZ_DATE];
pub(super) const TRUNCATIONS: [u32; 3] =
    [F_DATE_TRUNC_TEXT_TIMESTAMP, F_DATE_TRUNC_TEXT_TIMESTAMPTZ, F_DATE_TRUNC_TEXT_TIMESTAMPTZ_TEXT];
/// How far a prepared plan may be from the day it was made.
const PLAN_DAYS: i64 = 3650;

/// The date of a constant text such as `2024-01-31`; an empty range for NULL.
fn iso_date(expr: Expr<'_>) -> Values {
    let Some(text) = constant(expr) else { return Ok(None) };
    if text.constisnull() {
        return Ok((text.consttype() < sift_abi::pg::FIRST_NORMAL_OID).then_some(Range::EMPTY));
    }
    Ok(exprs::text(text)?.and_then(|text| parse_iso_date(text.as_bytes())).map(Range::of))
}
/// The dates that a cast of constant texts gives.
pub(in crate::ile) fn cast_dates(node: Item<'_>) -> Values {
    let cast = node.cast::<sys::CoerceViaIO>().filter(|cast| cast.resulttype() == DATEOID);
    let Some(text) = cast.and_then(PgRef::<sys::CoerceViaIO>::arg) else { return Ok(None) };
    let Some(case) = text.cast::<sys::CaseExpr>() else { return iso_date(Some(text)) };
    let results = case.args().of::<sys::CaseWhen>().map(PgRef::<sys::CaseWhen>::result);
    let mut dates = Range::EMPTY;
    for result in results.chain(case.defresult().map(Some)) {
        let Some(date) = iso_date(result)? else { return Ok(None) };
        dates = dates.hull(date);
    }
    Ok(Some(dates))
}

/// The dates of a constant or computed range; the highest number for a range without end, empty for an empty one.
fn range_dates(node: Item<'_>) -> Values {
    if let Some(range) = node.cast::<sys::Const>() {
        let Some(range) = exprs::range(range, DATEOID)? else { return Ok(None) };
        if range.is_empty {
            return Ok(Some(Range::EMPTY));
        }
        let finite_day = |end: Option<exprs::RangeEnd>, step| {
            let end = end.map(|end| (i64::from(end.value as i32), end.inclusive))?;
            (!Range::of(end.0).has_date_infinity()).then_some(if end.1 { end.0 } else { end.0 + step })
        };
        let high = finite_day(range.high, -1).unwrap_or(i64::MAX);
        return Ok(finite_day(range.low, 1).map(|low| Range::new(low, high)));
    }
    let made = node
        .cast::<sys::FuncExpr>()
        .filter(|call| matches!(call.funcid(), F_DATERANGE_DATE_DATE | F_DATERANGE_DATE_DATE_TEXT));
    Ok(made.and_then(|call| {
        let end =
            |at| stored(call.args().get(at)?, &[DATEOID]).filter(|day| !day.is_empty() && !day.has_date_infinity());
        Some(Range::new(end(0)?.low, end(1)?.low))
    }))
}
/// Whether every date or timestamp in the range can be truncated.
fn is_range_far_from_ends(node: Item<'_>, kind: u32, check_high: bool) -> Found {
    if kind == DATEOID {
        return Ok(range_dates(node)?.is_some_and(|dates| {
            dates.is_empty()
                || (dates.low >= TIMESTAMP_DATES.low + TRUNC_DAYS
                    && (!check_high || dates.high <= TIMESTAMP_DATES.high - TRUNC_DAYS))
        }));
    }
    let Some(range) = node.cast().map_or(Ok(None), |range| exprs::range(range, kind))? else { return Ok(false) };
    let is_far =
        |end: Option<exprs::RangeEnd>, high| end.is_some_and(|end| is_far_from_ends(kind, end.value as i64, high));
    Ok(range.is_empty || (is_far(range.low, check_high) && (!check_high || is_far(range.high, true))))
}

/// The days of a constant interval; an empty range for NULL.
fn constant_days(node: Item<'_>) -> Option<Range> {
    let constant = node.cast::<sys::Const>().filter(|constant| constant.consttype() == INTERVALOID)?;
    exprs::interval(constant)
        .map_or(Some(Range::EMPTY), |interval| interval_days(interval.month, interval.day, interval.time))
}

/// The date below `date(date_trunc(unit, date::timestamp))`, and those of its values that give a date in `target`.
fn before_truncation<'a>(node: Item<'a>, target: Range) -> Result<Option<(Expr<'a>, Range)>, SiftError> {
    let truncated = node.cast::<sys::FuncExpr>().and_then(|call| only_arg(call, &TO_DATE)?.cast::<sys::FuncExpr>());
    let Some(truncated) = truncated.filter(|call| TRUNCATIONS[..2].contains(&call.funcid())) else { return Ok(None) };
    let (unit, time) = (truncated.args().get(0), truncated.args().get(1).and_then(exprs::unrelabeled));
    let Some(cast) = time.and_then(PgRef::cast::<sys::FuncExpr>) else { return Ok(None) };
    let Some(date) = only_arg(cast, &FROM_DATE) else { return Ok(None) };
    let unit = constant(unit).map_or(Ok(None), exprs::text)?;
    let Some(days) = unit.and_then(|unit| trunc_unit_days(&unit)) else { return Ok(None) };
    let dates = TIMESTAMP_DATES.shrunk(i64::from(cast.funcid() == F_TIMESTAMPTZ_DATE));
    Ok(Some((Some(date), dates.meet(Range::new(target.low + days, target.high)))))
}

impl<'a> Facts<'a> {
    /// The dates of a constant or of a column of a VALUES list, with the infinite ones.
    fn dates_of(self, node: Item<'a>) -> Values {
        let dates = match node.cast::<sys::Var>() {
            Some(column) => {
                self.cells(column).map_or(Ok(None), |cells| cells.hull(|cell| Ok(stored(cell, &[DATEOID]))))?
            }
            None => stored(node, &[DATEOID]),
        };
        Ok(dates.filter(|dates| !dates.is_empty()))
    }

    /// Whether each value of the date is NULL or in `target`.
    pub(crate) fn has_date_in(self, date: Expr<'a>, target: Range, allow_infinite: bool) -> Found {
        self.has_date_in_at(date, target, allow_infinite, 0)
    }
    fn has_date_in_at(self, date: Expr<'a>, target: Range, allow_infinite: bool, depth: u32) -> Found {
        let Some(node) = date.filter(|_| depth <= MAX_NESTING).and_then(exprs::unrelabeled) else { return Ok(false) };
        let has_part_in = |part, target| self.has_date_in_at(part, target, allow_infinite, depth + 1);
        if let Some(case) = node.cast::<sys::CaseExpr>() {
            for when in case.args().of::<sys::CaseWhen>() {
                if !has_part_in(when.result(), target)? {
                    return Ok(false);
                }
            }
            return Ok(case.defresult().is_none() || has_part_in(case.defresult(), target)?);
        }
        if depth < MAX_NESTING
            && let Some(dates) = cast_dates(node)?
        {
            return Ok(dates.is_empty() || dates.within(target));
        }
        if let Some((date, target)) = before_truncation(node, target)? {
            return Ok(!target.is_empty() && has_part_in(date, target)?);
        }
        if let Some(value) = node.cast::<sys::Const>() {
            return Ok(value.constisnull()
                || stored(node, &[DATEOID])
                    .is_some_and(|day| if day.has_date_infinity() { allow_infinite } else { day.within(target) }));
        }
        if let Some(value) = node.cast::<sys::SQLValueFunction>() {
            let today =
                if value.op() == SQLValueFunctionOp::SVFOP_CURRENT_DATE { exprs::current_date()? } else { None };
            return Ok(today.is_some_and(|today| {
                Range::new(i64::from(today) - PLAN_DAYS, i64::from(today) + PLAN_DAYS).within(target)
            }));
        }
        let Some(column) = node.cast::<sys::Var>().filter(|column| column.vartype() == DATEOID) else {
            return Ok(false);
        };
        let mut window = Window::new(DATES);
        if let Some(dates) = self.dates_of(node)? {
            if !dates.has_date_infinity() {
                if dates.within(target) {
                    return Ok(true);
                }
                window.keep(dates);
            } else if !allow_infinite {
                return Ok(false);
            }
        }
        if self.quals.is_none() && !window.is_finite() {
            return Ok(false);
        }
        for clause in self.conjuncts() {
            let in_arm = |arm: Self| arm.has_date_in_at(date, target, allow_infinite, depth + 1);
            match self.holds_in_arms(clause, depth, in_arm)? {
                Some(true) => return Ok(true),
                Some(false) => continue,
                None => {}
            }
            if let Some((strategy, other)) = compared(clause, column, DATEOID)?
                && let Some(dates) = self.dates_of(other)?
            {
                window.compare_date(strategy, dates);
            }
        }
        Ok((allow_infinite || window.is_finite()) && window.range.within(target))
    }

    /// As [`Self::has_date_in`] for a date or timestamp and a range of timestamps.
    pub(in crate::ile) fn has_time_in(self, time: Expr<'a>, target: Range, allow_infinite: bool) -> Found {
        let Some(node) = time.and_then(exprs::unrelabeled) else { return Ok(false) };
        let (kind, days) = (exprs::type_of(Some(node))?, target.whole_days());
        let has_day_in =
            |date, dates| Ok(!days.is_empty() && self.has_date_in(date, days.meet(dates), allow_infinite)?);
        if kind == DATEOID {
            return has_day_in(Some(node), TIMESTAMP_DATES);
        }
        if let Some(call) = node.cast::<sys::FuncExpr>() {
            let dates = TIMESTAMP_DATES.shrunk(i64::from(call.funcid() == F_TIMESTAMPTZ_DATE));
            return only_arg(call, &FROM_DATE).map_or(Ok(false), |date| has_day_in(Some(date), dates));
        }
        let times = [TIMESTAMPOID, TIMESTAMPTZOID];
        if let Some(value) = node.cast::<sys::Const>() {
            return Ok(value.constisnull()
                || stored(node, &times).is_some_and(|time| {
                    if matches!(time.low, i64::MIN | i64::MAX) { allow_infinite } else { time.within(target) }
                }));
        }
        let Some(column) = node.cast::<sys::Var>().filter(|_| times.contains(&kind) && self.quals.is_some()) else {
            return Ok(false);
        };
        let mut window = Window::new(TIMESTAMPS);
        for clause in self.conjuncts() {
            if let Some((strategy, other)) = compared(clause, column, kind)?
                && let Some(time) = stored(other, &[kind]).filter(|time| !time.is_empty())
            {
                window.compare_time(strategy, time.low);
            }
        }
        Ok((allow_infinite || window.is_finite()) && window.range.within(target))
    }

    /// The days by which the interval may move a date; only 0 for NULL.
    pub(crate) fn interval_days(self, interval: Expr<'a>) -> Values {
        let Some(node) = interval.and_then(exprs::unrelabeled) else { return Ok(None) };
        let days = match node.cast::<sys::Var>() {
            Some(column) => {
                self.cells_below(column).map_or(Ok(None), |cells| cells.hull(|cell| Ok(constant_days(cell))))?
            }
            None => constant_days(node),
        };
        Ok(days.map(|days| if days.is_empty() { Range::of(0) } else { days }))
    }

    /// The days of a date or timestamp, all finite.
    pub(super) fn days_of(self, time: Expr<'a>) -> Values {
        let Some(node) = time.and_then(exprs::unrelabeled) else { return Ok(None) };
        if let Some(value) = node.cast::<sys::Const>() {
            let day = if value.constisnull() { Some(Range::of(0)) } else { stored(node, &[DATEOID]) };
            return Ok(day.filter(|day| !day.has_date_infinity()));
        }
        if let Some(call) = node.cast::<sys::FuncExpr>() {
            let Some(arg) = only_arg(call, &TO_DATE).or_else(|| only_arg(call, &FROM_DATE)) else { return Ok(None) };
            let truncated = arg.cast::<sys::FuncExpr>().filter(|call| TRUNCATIONS.contains(&call.funcid()));
            let (time, back) = truncated.map_or((Some(arg), 1), |call| (call.args().get(1), TRUNC_DAYS));
            return Ok(self.days_of(time)?.map(|days| Range::new(days.low - back, days.high + 1)));
        }
        let Some(column) =
            node.cast::<sys::Var>().filter(|column| column.vartype() == DATEOID && column.varlevelsup() == 0)
        else {
            return Ok(None);
        };
        let mut window = Window::new(Range::new(i32::MIN.into(), i32::MAX.into()));
        for clause in self.conjuncts() {
            if let Some(range) = containing_range(clause, column)? {
                let bounded = |range| Ok(range_dates(range)?.filter(|dates| dates.high != i64::MAX));
                let below = range.cast::<sys::Var>().and_then(|column| self.cells_below(column));
                if let Some(dates) = below.map_or_else(|| bounded(range), |cells| cells.hull(bounded))? {
                    window.keep(dates);
                }
            } else if let Some((strategy, other)) = compared(clause, column, DATEOID)?
                && let Some(dates) = self.dates_of(other)?.filter(|dates| !dates.has_date_infinity())
            {
                window.compare_date(strategy, dates);
            }
        }
        Ok(Some(window.range).filter(|range| window.is_finite() && !range.is_empty()))
    }

    /// Whether each value of the date or timestamp is so far from the ends of its type that it can be truncated.
    pub(in crate::ile) fn is_truncatable(self, time: Expr<'a>, check_high: bool) -> Found {
        self.is_truncatable_at(time, check_high, 0)
    }
    fn is_truncatable_at(self, mut time: Expr<'a>, mut check_high: bool, depth: u32) -> Found {
        let column = loop {
            let Some(node) = time.and_then(exprs::unrelabeled) else { return Ok(false) };
            let Some(call) = node.cast::<sys::FuncExpr>() else { break node.cast::<sys::Var>() };
            let to_date = only_arg(call, &TO_DATE);
            check_high |= to_date.is_some();
            time = to_date.or_else(|| only_arg(call, &FROM_DATE));
            if time.is_none() {
                let args = call.args();
                if constant(args.get(0)).is_none() || !TRUNCATIONS.contains(&call.funcid()) {
                    return Ok(false);
                }
                (time, check_high) = (args.get(1), true);
            }
        };
        let Some(column) = column.filter(|column| column.varlevelsup() == 0) else { return Ok(false) };
        let kind = column.vartype();
        let (mut is_above, mut is_below) = (false, !check_high);
        for clause in self.conjuncts() {
            let in_arm = |arm: Self| arm.is_truncatable_at(Some(column.node()), check_high, depth + 1);
            match self.holds_in_arms(clause, depth, in_arm)? {
                Some(true) => return Ok(true),
                Some(false) => continue,
                None => {}
            }
            if let Some(range) = containing_range(clause, column)? {
                let is_far = |range| is_range_far_from_ends(range, kind, check_high);
                let below = range.cast::<sys::Var>().and_then(|column| self.cells_below(column));
                let is_far = match below {
                    Some(cells) => cells.hull(|cell| Ok(is_far(cell)?.then_some(Range::EMPTY)))?.is_some(),
                    None => is_far(range)?,
                };
                if is_far {
                    return Ok(true);
                }
            }
            let Some((strategy, other)) = compared(clause, column, kind)? else { continue };
            let values = if kind == DATEOID { self.dates_of(other)? } else { stored(other, &[kind]) };
            let Some(values) = values.filter(|values| !values.is_empty()) else { continue };
            is_above |= strategy >= 3 && is_far_from_ends(kind, values.low, false);
            is_below |= strategy <= 3 && is_far_from_ends(kind, values.high, true);
            if is_above && is_below {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
