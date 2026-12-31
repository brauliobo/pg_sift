//! Ranges of integers, dates, timestamps and intervals, for what is known of an expression before it runs.
//! Dates and timestamps are the numbers that PostgreSQL stores; the least and the greatest one are the infinities.

use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID, USECS_PER_DAY};
const POSTGRES_EPOCH_JDATE: i64 = 2_451_545;
const DATE_END_JULIAN: i64 = 2_147_483_494;
const TIMESTAMP_END_JULIAN: i64 = 109_203_528;
const MIN_TIMESTAMP: i64 = -211_813_488_000_000_000;
const END_TIMESTAMP: i64 = 9_223_371_331_200_000_000;
const DATE_BEGIN: i64 = i32::MIN as i64;
const DATE_END: i64 = i32::MAX as i64;
/// The days that `date_trunc` may move a date back.
pub const TRUNC_DAYS: i64 = 366_002;

/// Every finite date.
pub const DATES: Range = Range::new(-POSTGRES_EPOCH_JDATE, DATE_END_JULIAN - POSTGRES_EPOCH_JDATE - 1);
/// The dates that are also a timestamp.
pub const TIMESTAMP_DATES: Range = Range::new(-POSTGRES_EPOCH_JDATE, TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE - 1);
/// Every finite timestamp.
pub const TIMESTAMPS: Range = Range::new(MIN_TIMESTAMP, END_TIMESTAMP - 1);

const BT_LT: i32 = 1;
const BT_LE: i32 = 2;
const BT_EQ: i32 = 3;
const BT_GE: i32 = 4;
const BT_GT: i32 = 5;

/// The values from `low` to `high`; none when `low` is greater.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Range {
    pub low: i64,
    pub high: i64,
}
impl Range {
    pub const EMPTY: Self = Self::new(i64::MAX, i64::MIN);

    #[must_use]
    pub const fn new(low: i64, high: i64) -> Self {
        Self { low, high }
    }
    #[must_use]
    pub const fn of(value: i64) -> Self {
        Self::new(value, value)
    }
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.low > self.high
    }
    /// Whether the range has a value and `outer` has all of its values.
    #[must_use]
    pub const fn within(self, outer: Self) -> bool {
        !self.is_empty() && self.low >= outer.low && self.high <= outer.high
    }
    /// The values of both ranges.
    #[must_use]
    pub fn meet(self, other: Self) -> Self {
        Self::new(self.low.max(other.low), self.high.min(other.high))
    }
    /// The least range with the values of both.
    #[must_use]
    pub fn hull(self, other: Self) -> Self {
        if other.is_empty() { self } else { Self::new(self.low.min(other.low), self.high.max(other.high)) }
    }
    /// The range without its first and last `by` values.
    #[must_use]
    pub const fn shrunk(self, by: i64) -> Self {
        Self::new(self.low + by, self.high - by)
    }
    #[must_use]
    pub const fn has_date_infinity(self) -> bool {
        self.low == DATE_BEGIN || self.high == DATE_END
    }
    /// The full domain of an integer type.
    #[must_use]
    pub const fn of_type(kind: u32) -> Option<Self> {
        match kind {
            INT2OID => Some(Self::new(i16::MIN as i64, i16::MAX as i64)),
            INT4OID => Some(Self::new(i32::MIN as i64, i32::MAX as i64)),
            INT8OID => Some(Self::new(i64::MIN, i64::MAX)),
            _ => None,
        }
    }
    /// The whole days of a range of microseconds.
    #[must_use]
    pub const fn whole_days(self) -> Self {
        Self::new(
            self.low / USECS_PER_DAY + (self.low % USECS_PER_DAY > 0) as i64,
            self.high / USECS_PER_DAY - (self.high % USECS_PER_DAY < 0) as i64,
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IntOp {
    Add,
    Subtract,
    Multiply,
    Divide,
    Remainder,
    Negate,
    Abs,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    Equal,
}
impl IntOp {
    /// The operator of a built-in function such as `int4pl` or `int84eq`, and the greatest value of its widest type.
    #[must_use]
    pub fn parse(function: &str) -> Option<(Self, i64)> {
        let rest = function.strip_prefix("int")?;
        let name = rest.trim_start_matches(['2', '4', '8']);
        let widths = &rest[..rest.len() - name.len()];
        let greatest = match widths.bytes().max().filter(|_| widths.len() <= 2)? {
            b'8' => i64::MAX,
            b'4' => i64::from(i32::MAX),
            _ => i64::from(i16::MAX),
        };
        let op = match name {
            "pl" => Self::Add,
            "mi" => Self::Subtract,
            "mul" => Self::Multiply,
            "div" => Self::Divide,
            "mod" => Self::Remainder,
            "um" => Self::Negate,
            "abs" => Self::Abs,
            "lt" => Self::Less,
            "le" => Self::LessEqual,
            "gt" => Self::Greater,
            "ge" => Self::GreaterEqual,
            "eq" => Self::Equal,
            _ => return None,
        };
        Some((op, greatest))
    }
    #[must_use]
    pub const fn is_unary(self) -> bool {
        matches!(self, Self::Negate | Self::Abs)
    }
    /// The operator with its arguments exchanged.
    #[must_use]
    pub const fn commuted(self) -> Self {
        match self {
            Self::Less => Self::Greater,
            Self::LessEqual => Self::GreaterEqual,
            Self::Greater => Self::Less,
            Self::GreaterEqual => Self::LessEqual,
            other => other,
        }
    }
    /// The values that compare so with `value`; `None` when this is no comparison.
    #[must_use]
    pub const fn matching(self, value: i64) -> Option<Range> {
        Some(match self {
            Self::Less => Range::new(i64::MIN, value.saturating_sub(1)),
            Self::LessEqual => Range::new(i64::MIN, value),
            Self::Greater => Range::new(value.saturating_add(1), i64::MAX),
            Self::GreaterEqual => Range::new(value, i64::MAX),
            Self::Equal => Range::of(value),
            _ => return None,
        })
    }
    /// The results for arguments of these ranges; a unary operator ignores `b`. `None` when one may not fit.
    #[must_use]
    pub fn results(self, a: Range, b: Range) -> Option<Range> {
        let of_corners = |[p, q, r, s]: [i64; 4]| Range::new(p.min(q).min(r).min(s), p.max(q).max(r).max(s));
        match self {
            Self::Add => Some(Range::new(a.low.checked_add(b.low)?, a.high.checked_add(b.high)?)),
            Self::Subtract => Some(Range::new(a.low.checked_sub(b.high)?, a.high.checked_sub(b.low)?)),
            Self::Multiply => Some(of_corners([
                a.low.checked_mul(b.low)?,
                a.low.checked_mul(b.high)?,
                a.high.checked_mul(b.low)?,
                a.high.checked_mul(b.high)?,
            ])),
            Self::Divide if b.low > 0 || b.high < 0 => Some(of_corners([
                a.low.checked_div(b.low)?,
                a.low.checked_div(b.high)?,
                a.high.checked_div(b.low)?,
                a.high.checked_div(b.high)?,
            ])),
            Self::Negate => Some(Range::new(a.high.checked_neg()?, a.low.checked_neg()?)),
            Self::Abs => {
                let ends = [a.low.checked_abs()?, a.high.checked_abs()?];
                let least = if a.low <= 0 && a.high >= 0 { 0 } else { ends[0].min(ends[1]) };
                Some(Range::new(least, ends[0].max(ends[1])))
            }
            _ => None,
        }
    }
}

/// What comparisons leave of the values of a column.
#[derive(Clone, Copy, Debug)]
pub struct Window {
    pub range: Range,
    /// The value is not minus infinity.
    pub is_above: bool,
    /// The value is not infinity.
    pub is_below: bool,
}
impl Window {
    #[must_use]
    pub const fn new(range: Range) -> Self {
        Self { range, is_above: false, is_below: false }
    }
    #[must_use]
    pub const fn is_finite(self) -> bool {
        self.is_above && self.is_below
    }
    pub fn keep(&mut self, range: Range) {
        *self = Self { range: self.range.meet(range), is_above: true, is_below: true };
    }
    /// Keeps the dates that compare so with some date of `bound`.
    pub fn compare_date(&mut self, strategy: i32, bound: Range) {
        let (from_begin, to_end) = (bound.low == DATE_BEGIN, bound.high == DATE_END);
        if strategy >= BT_EQ {
            let strict = strategy == BT_GT;
            self.is_above |= !from_begin || (strict && !to_end);
            if !from_begin && !(strict && bound.low == DATE_END) {
                self.range.low = self.range.low.max(bound.low + i64::from(strict));
            }
        }
        if strategy <= BT_EQ {
            let strict = strategy == BT_LT;
            self.is_below |= !to_end || (strict && !from_begin);
            if !to_end && !(strict && bound.high == DATE_BEGIN) {
                self.range.high = self.range.high.min(bound.high - i64::from(strict));
            }
        }
    }
    /// Keeps the timestamps that compare so with `time`.
    pub fn compare_time(&mut self, strategy: i32, time: i64) {
        if matches!(time, i64::MIN | i64::MAX) {
            let from_begin = time == i64::MIN;
            self.is_above |= strategy == if from_begin { BT_GT } else { BT_GE };
            self.is_below |= strategy == if from_begin { BT_LE } else { BT_LT };
            return;
        }
        if strategy >= BT_EQ {
            self.is_above = true;
            self.range.low = self.range.low.max(time + i64::from(strategy == BT_GT));
        }
        if strategy <= BT_EQ {
            self.is_below = true;
            self.range.high = self.range.high.min(time - i64::from(strategy == BT_LT));
        }
    }
}

/// Validates ISO `YYYY-MM-DD` bytes and returns PostgreSQL `DateADT` (`date2j - POSTGRES_EPOCH_JDATE`).
#[must_use]
pub fn parse_iso_date(s: &[u8]) -> Option<i64> {
    const MDAYS: [i32; 12] = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if s.len() != 10 || s[4] != b'-' || s[7] != b'-' {
        return None;
    }
    for (i, &b) in s.iter().enumerate() {
        if i != 4 && i != 7 && !b.is_ascii_digit() {
            return None;
        }
    }
    let y = i32::from(s[0] - b'0') * 1000
        + i32::from(s[1] - b'0') * 100
        + i32::from(s[2] - b'0') * 10
        + i32::from(s[3] - b'0');
    let m = i32::from(s[5] - b'0') * 10 + i32::from(s[6] - b'0');
    let d = i32::from(s[8] - b'0') * 10 + i32::from(s[9] - b'0');
    if !(1..=9999).contains(&y) || !(1..=12).contains(&m) || d < 1 {
        return None;
    }
    let leap = m == 2 && ((y % 4 == 0 && y % 100 != 0) || y % 400 == 0);
    if d > MDAYS[(m - 1) as usize] + i32::from(leap) {
        return None;
    }
    let (yy, mm) = if m > 2 { (y + 4800, m + 1) } else { (y + 4799, m + 13) };
    let century = yy / 100;
    let julian = yy * 365 + yy / 4 - century + century / 4 + (mm * 7834) / 256 + d - 32167;
    Some(i64::from(julian) - POSTGRES_EPOCH_JDATE)
}

/// The results of `extract(field from date)`, and whether an infinite date gives NULL.
#[must_use]
pub fn extract_date_field(field: &str) -> Option<(Range, bool)> {
    const FIELDS: [(&str, Range, bool); 12] = [
        ("month", Range::new(1, 12), true),
        ("day", Range::new(1, 31), true),
        ("doy", Range::new(1, 366), true),
        ("dow", Range::new(0, 6), true),
        ("isodow", Range::new(1, 7), true),
        ("quarter", Range::new(1, 4), true),
        ("week", Range::new(1, 53), true),
        ("year", Range::new(-4713, 5_874_897), false),
        ("isoyear", Range::new(-4713, 5_874_897), false),
        ("decade", Range::new(-472, 587_489), false),
        ("century", Range::new(-48, 58_749), false),
        ("millennium", Range::new(-5, 5_875), false),
    ];
    FIELDS
        .iter()
        .find(|(name, ..)| field.eq_ignore_ascii_case(name))
        .map(|&(_, results, of_finite)| (results, of_finite))
}

/// The most days that `date_trunc` with this unit moves a date back.
#[must_use]
pub fn trunc_unit_days(unit: &str) -> Option<i64> {
    match unit.to_ascii_lowercase().as_str() {
        "microsecond" | "microseconds" | "millisecond" | "milliseconds" | "second" | "seconds" | "minute"
        | "minutes" | "hour" | "hours" | "day" | "days" => Some(1),
        "week" | "weeks" => Some(7),
        "month" | "months" => Some(31),
        "quarter" | "quarters" => Some(92),
        "year" | "years" => Some(366),
        "decade" | "decades" | "century" | "centuries" | "millennium" | "millennia" => Some(TRUNC_DAYS),
        _ => None,
    }
}

/// The days by which adding a finite interval may move a date, with every value between the steps of the addition.
#[must_use]
pub fn interval_days(months: i32, days: i32, time_us: i64) -> Option<Range> {
    let time_days = time_us / USECS_PER_DAY;
    if !(-1_000_000..=1_000_000).contains(&months)
        || !(-30_000_000..=30_000_000).contains(&days)
        || !(-30_000_000..=30_000_000).contains(&time_days)
    {
        return None;
    }
    let months = i64::from(months);
    let of_months = Range::EMPTY.hull(Range::of(months * 28)).hull(Range::of(months * 31));
    let with_days = Range::new(of_months.low + i64::from(days), of_months.high + i64::from(days));
    let with_time = Range::new(
        with_days.low + time_days - i64::from(time_us % USECS_PER_DAY < 0),
        with_days.high + time_days + i64::from(time_us % USECS_PER_DAY > 0),
    );
    Some(Range::of(0).hull(of_months).hull(with_days).hull(with_time))
}

/// Whether a date or timestamp is finite and stays in range when it is truncated; `check_high` also guards the end.
#[must_use]
pub const fn is_far_from_ends(kind: u32, value: i64, check_high: bool) -> bool {
    match kind {
        DATEOID => {
            value != DATE_BEGIN
                && value != DATE_END
                && value >= TIMESTAMP_DATES.low + TRUNC_DAYS
                && (!check_high || value <= TIMESTAMP_DATES.high - TRUNC_DAYS)
        }
        TIMESTAMPOID | TIMESTAMPTZOID => {
            let inner = TIMESTAMPS.shrunk(TRUNC_DAYS * USECS_PER_DAY);
            value != i64::MIN && value != i64::MAX && value >= inner.low && (!check_high || value <= inner.high)
        }
        _ => false,
    }
}

/// The dates to which `days` can be added.
#[must_use]
pub fn dates_before_shift(days: i64) -> Range {
    DATES.meet(Range::new(DATES.low - days, DATES.high - days))
}
