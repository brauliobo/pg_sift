//! Turns conditions on the time column into bounds of it.

use sift_plan_ir::query::{Call, CallForm, ExprId, Exprs, Facts, TimeRange, Value};

use super::label::{Scope, constant_type};
use super::time::TimeType;
use super::{Cmp, PlanHost};
use crate::window::{
    BOUND_UTC_ONLY, FN_DATE_TIMESTAMP, FN_DATE_TIMESTAMPTZ, OID_DATE, PG_END_TIMESTAMP, parse_time_grain,
    unwrap_date_cast_bound, unwrap_date_trunc_bound,
};
use sift_host::pg_consts_shared::{F_DATE_TRUNC_TEXT_TIMESTAMP, F_DATE_TRUNC_TEXT_TIMESTAMPTZ, F_TIMESTAMP_DATE};
use sift_plan_ir::plan_consts::{
    F_DATE_TRUNC_TEXT_TIMESTAMPTZ_TEXT, F_ELEM_CONTAINED_BY_RANGE, F_RANGE_CONTAINS_ELEM, OID_DATERANGE, OID_TSRANGE,
    OID_TSTZRANGE,
};

pub(super) const DATE_TRUNC: [u32; 3] =
    [F_DATE_TRUNC_TEXT_TIMESTAMP, F_DATE_TRUNC_TEXT_TIMESTAMPTZ, F_DATE_TRUNC_TEXT_TIMESTAMPTZ_TEXT];

/// `time <cmp> value`. `utc_only` marks a bound that holds only when the session time zone is UTC.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct Bound {
    pub value: ExprId,
    pub cmp: Cmp,
    pub utc_only: bool,
}

/// The bounds of one period.
#[derive(Clone, Default, Eq, PartialEq, Debug)]
pub struct TimeBounds {
    pub time_type: Option<TimeType>,
    pub lo: Vec<Bound>,
    pub hi: Vec<Bound>,
}

/// One side of a condition: the time column, or a cast or truncation of it, compared with a value.
#[derive(Copy, Clone)]
struct Test {
    time: ExprId,
    bound: Bound,
    /// The upper bound of an equality.
    hi: Option<Bound>,
}

impl Bound {
    const fn new(value: ExprId, cmp: Cmp) -> Self {
        Self { value, cmp, utc_only: false }
    }

    fn constant(exprs: &mut Exprs, ty: u32, value: i64, strategy: i32) -> Option<Self> {
        Some(Self {
            value: exprs.constant(Value::Word(value), constant_type(ty)),
            cmp: Cmp::from_strategy(strategy & !BOUND_UTC_ONLY)?,
            utc_only: strategy & BOUND_UTC_ONLY != 0,
        })
    }
}

impl TimeBounds {
    fn push(&mut self, bound: Bound) {
        match bound.cmp {
            Cmp::Greater | Cmp::GreaterEqual => self.lo.push(bound),
            Cmp::Less | Cmp::LessEqual | Cmp::Equal => self.hi.push(bound),
        }
    }

    /// The bounds that all of `conditions` set. `None` when one of them is not a bound of the time column.
    pub fn of_all<H: PlanHost>(
        exprs: &mut Exprs,
        host: &mut H,
        scope: &Scope,
        conditions: &[ExprId],
    ) -> Result<Option<Self>, H::Error> {
        let mut bounds = Self::default();
        for &condition in conditions {
            if !bounds.add(exprs, host, scope, condition)? {
                return Ok(None);
            }
        }
        Ok(Some(bounds))
    }

    /// Adds the bounds `condition` sets. False when it is not a bound of the time column.
    pub fn add<H: PlanHost>(
        &mut self,
        exprs: &mut Exprs,
        host: &mut H,
        scope: &Scope,
        condition: ExprId,
    ) -> Result<bool, H::Error> {
        let Some(Call { form: CallForm::Operator, function, operator, args, .. }) = exprs.as_call(condition) else {
            return Ok(false);
        };
        let &[left, right] = &**args else {
            return Ok(false);
        };
        let (function, mut operator) = (*function, Some(*operator));
        let (mut left, mut right) = (exprs.strip_relabel(left), exprs.strip_relabel(right));
        if let Some(bounds) = range_bounds(exprs, scope, function, left, right) {
            return Ok(self.add_range(exprs, scope, bounds));
        }
        if !reads_time(exprs, scope, left) && reads_time(exprs, scope, right) {
            core::mem::swap(&mut left, &mut right);
            operator = operator.map_or(Ok(None), |operator| host.commutator(operator))?;
        }
        let Some(operator) = operator.filter(|_| is_time(exprs, right) && is_run_constant(exprs, right)) else {
            return Ok(false);
        };
        let plain = exprs.as_column(left).is_some();
        let mut cmp = host.comparison(operator, exprs.ty(left).oid)?;
        if cmp.is_none() && plain {
            cmp = host.index_comparison(operator)?;
        }
        let Some(cmp) = cmp.filter(|&cmp| cmp != Cmp::Equal || !plain) else {
            return Ok(false);
        };
        let Some(test) = unwrap_time(exprs, scope, left, Bound::new(right, cmp)) else {
            return Ok(false);
        };
        if !is_time(exprs, test.bound.value) {
            return Ok(false);
        }
        self.time_type = TimeType::from_oid(exprs.ty(test.time).oid);
        self.push(test.bound);
        test.hi.into_iter().for_each(|hi| self.push(hi));
        Ok(self.time_type.is_some())
    }

    fn add_range(&mut self, exprs: &mut Exprs, scope: &Scope, (time, [lo, hi]): (ExprId, [Bound; 2])) -> bool {
        let tests = [lo, hi].map(|bound| unwrap_time(exprs, scope, time, bound));
        let [Some(lo), Some(hi)] = tests else {
            return false;
        };
        let time_type = TimeType::from_oid(exprs.ty(lo.time).oid);
        if lo.hi.is_some() || hi.hi.is_some() || time_type.is_none() {
            return false;
        }
        self.time_type = time_type;
        self.lo.push(lo.bound);
        self.hi.push(hi.bound);
        true
    }
}

/// `time <@ range` or `range @> time` with a constant range, as a lower and an upper bound of `time`.
fn range_bounds(
    exprs: &mut Exprs,
    scope: &Scope,
    function: u32,
    left: ExprId,
    right: ExprId,
) -> Option<(ExprId, [Bound; 2])> {
    let (time, range) = match function {
        F_ELEM_CONTAINED_BY_RANGE => (left, right),
        F_RANGE_CONTAINS_ELEM => (right, left),
        _ => return None,
    };
    let ty = match exprs.ty(range).oid {
        OID_DATERANGE => TimeType::Date,
        OID_TSRANGE => TimeType::Timestamp,
        OID_TSTZRANGE => TimeType::TimestampTz,
        _ => return None,
    };
    if !reads_time(exprs, scope, time) || exprs.ty(time).oid != ty.oid() {
        return None;
    }
    let range = match exprs.as_const(range)? {
        Value::Null => TimeRange::Empty,
        value => TimeRange::from_bytes(value.bytes()?, ty == TimeType::Date)?,
    };
    let (begin, end) = ty.infinities();
    let (lo, hi, hi_cmp) = match range {
        TimeRange::Empty => (Value::Null, Value::Null, Cmp::Less),
        TimeRange::Bounds { lo, hi } => {
            let lo = lo.map_or(Some(begin), |(lo, inclusive)| half_open(ty, lo, inclusive))?;
            let hi_cmp = if hi.is_none() { Cmp::LessEqual } else { Cmp::Less };
            let hi = hi.map_or(Some(end), |(hi, inclusive)| half_open(ty, hi, !inclusive))?;
            (Value::Word(lo), Value::Word(hi), hi_cmp)
        }
    };
    let mut constant = |value| exprs.constant(value, constant_type(ty.oid()));
    Some((time, [Bound::new(constant(lo), Cmp::GreaterEqual), Bound::new(constant(hi), hi_cmp)]))
}

/// The end of a `[lo, hi)` range: `value`, or the next value when `keep` is false.
fn half_open(ty: TimeType, value: i64, keep: bool) -> Option<i64> {
    match (ty.is_finite(value), keep) {
        (false, _) => None,
        (true, true) => Some(value),
        (true, false) if ty == TimeType::Date => ty.next(value),
        (true, false) => (value < PG_END_TIMESTAMP).then(|| value + 1),
    }
}

/// Moves a cast or `date_trunc` of the time column over to the other side of the comparison.
fn unwrap_time(exprs: &mut Exprs, scope: &Scope, time: ExprId, bound: Bound) -> Option<Test> {
    if scope.is_time(exprs, time) {
        return Some(Test { time, bound, hi: None });
    }
    let call = exprs.as_call(time).filter(|call| call.form == CallForm::Function)?;
    let args: Vec<ExprId> = call.args.iter().map(|&arg| exprs.strip_relabel(arg)).collect();
    match (call.function, &*args) {
        (F_TIMESTAMP_DATE, &[column]) if scope.is_time(exprs, column) => {
            let ok = exprs.ty(column).oid == OID_DATE && bound.cmp != Cmp::Equal;
            ok.then_some(Test { time: column, bound, hi: None })
        }
        (FN_DATE_TIMESTAMP | FN_DATE_TIMESTAMPTZ, &[column]) if scope.is_time(exprs, column) => {
            unwrap_date(exprs, column, bound)
        }
        (function, &[unit, column, ref zone @ ..]) if DATE_TRUNC.contains(&function) => {
            let ok = zone.len() <= 1 && scope.is_time(exprs, column);
            ok.then(|| unwrap_trunc(exprs, unit, column, zone.first().copied(), bound))?
        }
        _ => None,
    }
}

/// `column::date <cmp> date`.
fn unwrap_date(exprs: &mut Exprs, column: ExprId, bound: Bound) -> Option<Test> {
    if exprs.ty(bound.value).oid != OID_DATE {
        return None;
    }
    let constant = exprs.as_const(bound.value);
    let date = constant.and_then(Value::word).and_then(|date| i32::try_from(date).ok());
    let is_null = constant.is_some_and(Value::is_null);
    let moved = unwrap_date_cast_bound(bound.cmp.strategy(), constant.is_some(), is_null, date.unwrap_or(0));
    if !moved.ok {
        return None;
    }
    let lower = if moved.replace_rhs_with_date {
        Bound::constant(exprs, OID_DATE, i64::from(moved.new_rhs_date), moved.new_strat)?
    } else {
        Bound::new(bound.value, Cmp::from_strategy(moved.new_strat)?)
    };
    let hi = if moved.has_hi {
        Some(Bound::constant(exprs, OID_DATE, i64::from(moved.hi_date), moved.hi_strat)?)
    } else {
        None
    };
    Some(Test { time: column, bound: lower, hi })
}

/// `date_trunc(unit, column [, zone]) <cmp> timestamp`.
fn unwrap_trunc(exprs: &mut Exprs, unit: ExprId, column: ExprId, zone: Option<ExprId>, bound: Bound) -> Option<Test> {
    let grain = parse_time_grain(text(exprs, unit)?)?;
    let is_utc = zone.and_then(|zone| text(exprs, zone)).is_some_and(|zone| zone.eq_ignore_ascii_case("UTC"));
    let value = exprs.as_const(bound.value)?.word()?;
    let ty = exprs.ty(bound.value).oid;
    let nargs = if zone.is_some() { 3 } else { 2 };
    let moved = unwrap_date_trunc_bound(nargs, exprs.ty(column).oid, ty, value, grain, bound.cmp.strategy(), is_utc);
    if !moved.ok {
        return None;
    }
    let lower = Bound::constant(exprs, ty, moved.lo_val, moved.lo_strat)?;
    let hi = if moved.has_hi { Some(Bound::constant(exprs, ty, moved.hi_val, moved.hi_strat)?) } else { None };
    Some(Test { time: column, bound: lower, hi })
}

pub(super) fn text(exprs: &Exprs, expr: ExprId) -> Option<&str> {
    core::str::from_utf8(exprs.as_const(expr)?.bytes()?).ok()
}

fn reads_time(exprs: &Exprs, scope: &Scope, expr: ExprId) -> bool {
    match exprs.as_call(expr) {
        Some(Call { form: CallForm::Function, args, .. }) => match **args {
            [arg] | [_, arg] | [_, arg, _] => reads_time(exprs, scope, exprs.strip_relabel(arg)),
            _ => false,
        },
        _ => scope.is_time(exprs, expr),
    }
}

fn is_time(exprs: &Exprs, expr: ExprId) -> bool {
    TimeType::from_oid(exprs.ty(expr).oid).is_some()
}

/// The value is the same for the whole run of the query.
fn is_run_constant(exprs: &Exprs, expr: ExprId) -> bool {
    exprs.rels(expr).is_empty() && !exprs.facts(expr).has_any(Facts::VOLATILE | Facts::SUBPLAN | Facts::AGGREGATE)
}
