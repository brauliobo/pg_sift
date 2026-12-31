//! Time types and values. A date is a day count and a timestamp a microsecond count, both from 2000-01-01.

use sift_abi::pg::USECS_PER_DAY;
use sift_plan_ir::query::{Interval, Value};

use crate::window::{
    OID_DATE, OID_TIMESTAMP, OID_TIMESTAMPTZ, PG_END_TIMESTAMP, PG_MIN_TIMESTAMP, is_valid_pg_date, pg_days_to_ymd,
    pg_ymd_to_days, shift_ts_safe,
};

const EPOCH_1970: i64 = -10_957;

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum TimeType {
    Date,
    Timestamp,
    TimestampTz,
}

impl TimeType {
    pub const fn from_oid(oid: u32) -> Option<Self> {
        match oid {
            OID_DATE => Some(Self::Date),
            OID_TIMESTAMP => Some(Self::Timestamp),
            OID_TIMESTAMPTZ => Some(Self::TimestampTz),
            _ => None,
        }
    }

    pub const fn oid(self) -> u32 {
        match self {
            Self::Date => OID_DATE,
            Self::Timestamp => OID_TIMESTAMP,
            Self::TimestampTz => OID_TIMESTAMPTZ,
        }
    }

    /// The values of `-infinity` and `infinity`.
    pub const fn infinities(self) -> (i64, i64) {
        match self {
            Self::Date => (i32::MIN as i64, i32::MAX as i64),
            Self::Timestamp | Self::TimestampTz => (i64::MIN, i64::MAX),
        }
    }

    pub const fn is_finite(self, value: i64) -> bool {
        let (begin, end) = self.infinities();
        value != begin && value != end
    }

    /// The next value of the type, `None` at the end of its range.
    pub fn next(self, value: i64) -> Option<i64> {
        self.checked(value.checked_add(1)?)
    }

    /// The previous value of the type, `None` at the start of its range.
    pub fn previous(self, value: i64) -> Option<i64> {
        self.checked(value.checked_sub(1)?)
    }

    /// The last microsecond that an upper bound at `value` admits, `None` for `-infinity` and `infinity`.
    pub fn last_micros(self, value: i64, inclusive: bool) -> Option<i64> {
        let end = self.is_finite(value).then_some(value)?.checked_add(i64::from(inclusive))?;
        (if self == Self::Date { end.checked_mul(USECS_PER_DAY)? } else { end }).checked_sub(1)
    }

    fn checked(self, value: i64) -> Option<i64> {
        let valid = match self {
            Self::Date => i32::try_from(value).is_ok_and(is_valid_pg_date),
            Self::Timestamp | Self::TimestampTz => (PG_MIN_TIMESTAMP..PG_END_TIMESTAMP).contains(&value),
        };
        valid.then_some(value)
    }
}

/// The date of a text constant, when every session reads the text as the same date.
pub fn date_literal(text: &[u8]) -> Option<i64> {
    let text = text.trim_ascii();
    if text.eq_ignore_ascii_case(b"epoch") {
        return Some(EPOCH_1970);
    }
    if text.eq_ignore_ascii_case(b"infinity") || text.eq_ignore_ascii_case(b"+infinity") {
        return Some(TimeType::Date.infinities().1);
    }
    if text.eq_ignore_ascii_case(b"-infinity") {
        return Some(TimeType::Date.infinities().0);
    }
    let [y0, y1, y2, y3, b'-', m0, m1, b'-', d0, d1] = text else {
        return None;
    };
    let number =
        |digits: &[&u8]| digits.iter().try_fold(0, |n, &&d| d.is_ascii_digit().then(|| n * 10 + i32::from(d - b'0')));
    let ymd = (number(&[y0, y1, y2, y3])?, number(&[m0, m1])?, number(&[d0, d1])?);
    let days = pg_ymd_to_days(ymd.0, ymd.1.clamp(1, 12), ymd.2.clamp(1, 31));
    (ymd.0 > 0 && pg_days_to_ymd(days) == ymd).then_some(days)
}

/// `value + shift` as `to`, where `value` is a date or a timestamp without time zone. `None` when it leaves the range.
pub fn shift_time(from: TimeType, value: i64, shift: Interval, to: TimeType) -> Option<Value> {
    if !from.is_finite(value) {
        return None;
    }
    let micros = if from == TimeType::Date { value.checked_mul(USECS_PER_DAY)? } else { value };
    let shifted = shift_ts_safe(micros, shift.months, shift.days, shift.micros)?;
    Some(Value::Word(if to == TimeType::Date { shifted.div_euclid(USECS_PER_DAY) } else { shifted }))
}
