//! Groups by a truncated time column: `date_trunc(unit, time)`, cast and shifted by an interval or by days.

use sift_abi::pg::{INT4OID, INTERVALOID};
use sift_host::pg_consts_shared::{F_TIMESTAMP_DATE, F_TIMESTAMPTZ_DATE};
use sift_plan_ir::query::{Call, CallForm, ExprId, Exprs, Interval, Kind, Value};

use super::bound::{DATE_TRUNC, text};
use super::label::Scope;
use super::plan::PeriodShift;
use super::time::TimeType;
use crate::window::{
    FN_DATE_TIMESTAMP, FN_DATE_TIMESTAMPTZ, classify_month_group, classify_period_interval_op, is_period_day_int_op,
    parse_time_grain,
};

/// What is added to the truncated time.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum GroupShift {
    None,
    Constant(Interval),
    Period(PeriodShift),
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct TimeGroup {
    pub time_type: TimeType,
    /// A `GRAIN_*` code.
    pub grain: u8,
    /// Truncates in UTC and gives a timestamp with time zone.
    pub utc: bool,
    /// Depends on the session time zone.
    pub zoned: bool,
    pub shift: GroupShift,
}

impl Scope {
    /// Reads `expr` as a truncated time column, `None` when it is not one.
    pub fn time_group(&self, exprs: &Exprs, expr: ExprId) -> Option<TimeGroup> {
        let (inner, shift) = self.group_shift(exprs, exprs.strip_relabel(expr))?;
        let date = one_argument(exprs, inner, [FN_DATE_TIMESTAMP, FN_DATE_TIMESTAMPTZ]);
        let trunc = date.map_or(inner, |(_, arg)| arg);
        let call = function_call(exprs, trunc).filter(|call| DATE_TRUNC.contains(&call.function))?;
        let [unit, time, zone @ ..] = &*call.args else {
            return None;
        };
        let grain = parse_time_grain(text(exprs, *unit)?)?;
        if !zone.iter().all(|&zone| text(exprs, zone).is_some_and(|zone| zone.eq_ignore_ascii_case("UTC"))) {
            return None;
        }
        let cast = one_argument(exprs, *time, [F_TIMESTAMP_DATE, F_TIMESTAMPTZ_DATE]);
        let column = cast.map_or(*time, |(_, arg)| arg);
        if !self.is_time(exprs, column) {
            return None;
        }
        let column_type = exprs.ty(column).oid;
        let (utc, zoned) = classify_month_group(
            i32::try_from(call.args.len()).ok()?,
            date.is_some(),
            shift != GroupShift::None,
            exprs.ty(trunc).oid,
            column_type,
            cast.is_some_and(|(function, _)| function == F_TIMESTAMPTZ_DATE),
            matches!(shift, GroupShift::Period(_)),
            self.periods.is_some(),
            grain,
        )?;
        Some(TimeGroup { time_type: TimeType::from_oid(column_type)?, grain, utc, zoned, shift })
    }

    /// Splits `arg + shift`. `None` for a shift that is neither a finite constant nor a period column.
    fn group_shift(&self, exprs: &Exprs, expr: ExprId) -> Option<(ExprId, GroupShift)> {
        let cast = one_argument(exprs, expr, [FN_DATE_TIMESTAMP, FN_DATE_TIMESTAMPTZ]);
        let (outer, inner) = cast.unwrap_or((0, expr));
        let unshifted = Some((expr, GroupShift::None));
        let Some(Call { form: CallForm::Operator, function, args, .. }) = exprs.as_call(inner) else {
            return unshifted;
        };
        let (&[left, right], Some((arg_is_second, negated))) = (&**args, classify_period_interval_op(outer, *function))
        else {
            return unshifted;
        };
        let (arg, by) = if arg_is_second { (right, left) } else { (left, right) };
        let (arg, by) = (exprs.strip_relabel(arg), exprs.strip_relabel(by));
        let in_days = is_period_day_int_op(*function);
        if exprs.ty(by).oid != if in_days { INT4OID } else { INTERVALOID } {
            return None;
        }
        let shift = match exprs.kind(by) {
            Kind::Const(value) => GroupShift::Constant(constant_shift(value, in_days, negated)?),
            _ => GroupShift::Period(PeriodShift { position: self.period_position(exprs, by)?, negated }),
        };
        Some((arg, shift))
    }
}

fn constant_shift(value: &Value, in_days: bool, negated: bool) -> Option<Interval> {
    let shift = if in_days {
        Interval { days: i32::try_from(value.word()?).ok()?, ..Interval::default() }
    } else {
        Interval::from_bytes(value.bytes()?)?
    };
    if negated { shift.negated() } else { Some(shift) }
}

fn function_call(exprs: &Exprs, expr: ExprId) -> Option<&Call> {
    exprs.as_call(expr).filter(|call| call.form == CallForm::Function)
}

/// The function and the argument of a call of one of `functions` with one argument.
fn one_argument(exprs: &Exprs, expr: ExprId, functions: [u32; 2]) -> Option<(u32, ExprId)> {
    let call = function_call(exprs, expr).filter(|call| functions.contains(&call.function))?;
    match *call.args {
        [arg] => Some((call.function, exprs.strip_relabel(arg))),
        _ => None,
    }
}
