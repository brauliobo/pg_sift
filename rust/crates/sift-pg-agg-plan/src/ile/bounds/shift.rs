//! Whether a function that computes a date or moves one stays in its range.

use super::{Expr, Facts, Found, List, Range, stored};
use sift_abi::pg::INT4OID;
use sift_agg_exec::bounds::{TIMESTAMP_DATES, dates_before_shift};
use sift_pg_base::pg::exprs;
use sift_pg_sys::pg as sys;

/// The most days that an interval may move a date that can be truncated.
pub(in crate::ile) const MAX_DAYS: i64 = 200_000;

impl<'a> Facts<'a> {
    pub(in crate::ile) fn keeps_date(self, function: &str, args: List<'a>, ignore_bc_trunc: bool) -> Found {
        let (first, second) = (args.get(0), args.get(1));
        match (function, args.len()) {
            ("date_timestamp" | "date_timestamptz", 1) => {
                Ok(ignore_bc_trunc || self.is_timestamp(first, function == "date_timestamptz")?)
            }
            ("date_pli", 2) => self.keeps_date_after_days(first, second, 1),
            ("date_mii", 2) => self.keeps_date_after_days(first, second, -1),
            ("integer_pl_date", 2) => self.keeps_date_after_days(second, first, 1),
            ("date_pl_interval", 2) => self.keeps_date_after_interval(first, second, false),
            ("date_mi_interval", 2) => self.keeps_date_after_interval(first, second, true),
            ("interval_pl_date", 2) => self.keeps_date_after_interval(second, first, false),
            _ => Ok(false),
        }
    }

    /// Whether the date is also a timestamp.
    fn is_timestamp(self, date: Expr<'a>, with_zone: bool) -> Found {
        let dates = TIMESTAMP_DATES.shrunk(i64::from(with_zone));
        Ok(self.has_date_in(date, dates, true)?
            || self.days_of(date)?.is_some_and(|days| days.within(dates))
            || self.is_truncatable(date, true)?)
    }

    fn keeps_date_after_days(self, date: Expr<'a>, days: Expr<'a>, sign: i64) -> Found {
        if days.is_some_and(|days| days.cast::<sys::Const>().is_none()) {
            return Ok(exprs::type_of(days)? == INT4OID && Self { quals: None, ..self }.is_always(days, 0)?);
        }
        let Some(days) = days.and_then(|days| stored(days, &[INT4OID])) else { return Ok(false) };
        if days.is_empty() {
            return Ok(true);
        }
        let dates = dates_before_shift(sign * days.low);
        Ok(!dates.is_empty() && self.has_date_in(date, dates, true)?)
    }

    fn keeps_date_after_interval(self, date: Expr<'a>, interval: Expr<'a>, is_minus: bool) -> Found {
        let Some(days) = self.interval_days(interval)? else { return Ok(false) };
        let days = if is_minus { Range::new(-days.high, -days.low) } else { days };
        let dates = TIMESTAMP_DATES.shrunk(2);
        if self.days_of(date)?.is_some_and(|of| Range::new(of.low + days.low, of.high + days.high).within(dates)) {
            return Ok(true);
        }
        let before = dates.meet(Range::new(dates.low - days.low, dates.high - days.high));
        Ok((!before.is_empty() && self.has_date_in(date, before, true)?)
            || (days.within(Range::new(-MAX_DAYS, MAX_DAYS)) && self.is_truncatable(date, true)?))
    }
}
