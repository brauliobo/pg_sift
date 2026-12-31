//! Times that a query lists: those of `generate_series` and the time groups of a window.

use sift_abi::pg::{INTERVALOID, USECS_PER_DAY};
use sift_plan_ir::query::{ExprId, Exprs, Interval, Value};

use super::Cmp;
use super::span::{Bounds, Span, Window};
use super::time::{TimeType, shift_time};
use crate::window::ts_unit_bounds;

/// The most rows a list has.
pub const MAX_LISTED: usize = 256;

/// `generate_series(start, stop, step)` of constant timestamps and a step of whole months, each time as `to`.
pub fn month_series(exprs: &Exprs, args: [ExprId; 3], to: TimeType) -> Option<Vec<i64>> {
    let [start, stop, step] = args;
    let timestamp = |id| exprs.as_const(id)?.word().filter(|_| exprs.ty(id).oid == TimeType::Timestamp.oid());
    let (mut time, stop) = (timestamp(start)?, timestamp(stop)?);
    let step = exprs.as_const(step)?.bytes().filter(|_| exprs.ty(step).oid == INTERVALOID)?;
    let step = Interval::from_bytes(step).filter(|step| step.months > 0 && step.days == 0 && step.micros == 0)?;
    let mut times = Vec::new();
    while time <= stop {
        push(&mut times, time, Interval::default(), to)?;
        time = shift_time(TimeType::Timestamp, time, step, TimeType::Timestamp)?.word()?;
    }
    Some(times)
}

/// The start of every time group between constant bounds, plus `shift`, as `to`. A date bounds whole days.
pub fn time_groups(bounds: &[(Cmp, TimeType, i64)], grain: u8, shift: Interval, to: TimeType) -> Option<Vec<i64>> {
    let mut window = Bounds::default();
    for &(cmp, ty, value) in bounds {
        if !ty.is_finite(value) {
            return None;
        }
        if ty != TimeType::Date {
            window.tighten(cmp, value);
            continue;
        }
        let start = value.checked_mul(USECS_PER_DAY)?;
        let end = start.checked_add(USECS_PER_DAY)?;
        match cmp {
            Cmp::Less | Cmp::GreaterEqual => window.tighten(cmp, start),
            Cmp::LessEqual => window.tighten(Cmp::Less, end),
            Cmp::Greater => window.tighten(Cmp::GreaterEqual, end),
            Cmp::Equal => {
                window.tighten(Cmp::GreaterEqual, start);
                window.tighten(Cmp::Less, end);
            }
        }
    }
    let Window::Span(Span { lo: Some(lo), hi: Some(hi) }) = window.window(TimeType::Timestamp)? else {
        return None;
    };
    let mut times = Vec::new();
    let (mut start, mut next) = ts_unit_bounds(lo, grain)?;
    while start <= hi {
        push(&mut times, start, shift, to)?;
        (start, next) = ts_unit_bounds(next, grain)?;
    }
    Some(times)
}

fn push(times: &mut Vec<i64>, time: i64, shift: Interval, to: TimeType) -> Option<()> {
    let Value::Word(time) = shift_time(TimeType::Timestamp, time, shift, to)? else {
        return None;
    };
    times.push(time);
    (times.len() <= MAX_LISTED).then_some(())
}
