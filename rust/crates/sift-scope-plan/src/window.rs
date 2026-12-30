//! Pure-Rust time window bound rewriting, PostgreSQL proleptic Gregorian calendar
//! arithmetic, and whole-unit window checking (`src/agg/scope/window.c`).

/// Scope time grouping grain matching `ScopeTimeGrain` (`src/agg/star/ffi.h`).
pub const GRAIN_MONTH: u8 = 0;
pub const GRAIN_YEAR: u8 = 1;
pub const GRAIN_DAY: u8 = 2;
pub const GRAIN_QUARTER: u8 = 3;
pub const GRAIN_WEEK: u8 = 4;

/// Flag bit in `ScopeSpec.bound_strat` matching `SCOPE_BOUND_UTC_ONLY` (`src/agg/star/ffi.h`).
pub const BOUND_UTC_ONLY: i32 = 0x100;

/// PostgreSQL btree strategy numbers (`access/stratnum.h`).
pub const BT_LESS: i32 = 1;
pub const BT_LESS_EQUAL: i32 = 2;
pub const BT_EQUAL: i32 = 3;
pub const BT_GREATER_EQUAL: i32 = 4;
pub const BT_GREATER: i32 = 5;

/// PostgreSQL type OIDs (`catalog/pg_type_d.h`).
pub const OID_DATE: u32 = 1082;
pub const OID_TIMESTAMP: u32 = 1114;
pub const OID_TIMESTAMPTZ: u32 = 1184;

/// PostgreSQL function OIDs (`utils/fmgroids.h`).
pub const FN_DATE_TIMESTAMP: u32 = 2029;
pub const FN_DATE_TIMESTAMPTZ: u32 = 1178;
pub const FN_DATE_PLI: u32 = 1141;
pub const FN_DATE_MII: u32 = 1142;
pub const FN_INTEGER_PL_DATE: u32 = 2550;
pub const FN_DATE_PL_INTERVAL: u32 = 2071;
pub(crate) const FN_TIMESTAMP_PL_INTERVAL: u32 = 2032;
pub const FN_TIMESTAMPTZ_PL_INTERVAL: u32 = 1189;
pub const FN_DATE_MI_INTERVAL: u32 = 2072;
pub(crate) const FN_TIMESTAMP_MI_INTERVAL: u32 = 2033;
pub(crate) const FN_TIMESTAMPTZ_MI_INTERVAL: u32 = 1190;
pub(crate) const FN_INTERVAL_PL_DATE: u32 = 2546;
pub const FN_INTERVAL_PL_TIMESTAMP: u32 = 2548;
pub(crate) const FN_INTERVAL_PL_TIMESTAMPTZ: u32 = 2549;

/// PostgreSQL date/timestamp limits (`datatype/timestamp.h`, `utils/date.h`).
pub use sift_abi::pg::USECS_PER_DAY;
pub(crate) const PG_MIN_TIMESTAMP: i64 = -211_813_488_000_000_000;
pub(crate) const PG_END_TIMESTAMP: i64 = 9_223_371_331_200_000_000;
pub const PG_DATEVAL_NOBEGIN: i32 = i32::MIN;
pub const PG_DATEVAL_NOEND: i32 = i32::MAX;
pub const PG_DT_NOBEGIN: i64 = i64::MIN;
pub const PG_DT_NOEND: i64 = i64::MAX;
const PG_EPOCH_JDATE: i64 = 2_451_545;
const PG_DATE_END_JDATE: i64 = 2_147_483_494;
const PG_MIN_DATE: i32 = -PG_EPOCH_JDATE as i32;
const PG_END_DATE: i32 = (PG_DATE_END_JDATE - PG_EPOCH_JDATE) as i32;

/// True when `typid` is `date`, `timestamp`, or `timestamptz`.
#[inline]
pub const fn time_type_ok(typid: u32) -> bool {
    matches!(typid, OID_TIMESTAMPTZ | OID_TIMESTAMP | OID_DATE)
}

/// Parses a `date_trunc` unit name into a `ScopeTimeGrain` code.
#[inline]
pub fn parse_time_grain(unit: &str) -> Option<u8> {
    if unit.eq_ignore_ascii_case("month") {
        Some(GRAIN_MONTH)
    } else if unit.eq_ignore_ascii_case("quarter") {
        Some(GRAIN_QUARTER)
    } else if unit.eq_ignore_ascii_case("year") {
        Some(GRAIN_YEAR)
    } else if unit.eq_ignore_ascii_case("day") {
        Some(GRAIN_DAY)
    } else if unit.eq_ignore_ascii_case("week") {
        Some(GRAIN_WEEK)
    } else {
        None
    }
}

/// Validates finiteness and optionally negates a PG `Interval`.
#[inline]
pub const fn normalize_interval(
    month: i32,
    day: i32,
    time: i64,
    not_finite: bool,
    neg: bool,
) -> Option<(i32, i32, i64)> {
    if not_finite {
        return None;
    }
    if neg {
        if month == i32::MIN || day == i32::MIN || time == i64::MIN {
            return None;
        }
        Some((-month, -day, -time))
    } else {
        Some((month, day, time))
    }
}

/// True when `op_fn` shifts a `date` by an `int4` day count (`date +/- int4`, `int4 + date`).
#[inline]
pub const fn is_period_day_int_op(op_fn: u32) -> bool {
    matches!(op_fn, FN_DATE_PLI | FN_DATE_MII | FN_INTEGER_PL_DATE)
}

/// Classifies an interval or integer-day shift operator for `sift_agg_strip_period_interval`.
///
/// Returns `Some((arg_is_second, neg))` when the operator matches and is compatible
/// with `outer_cast_fn` (`0` for no outer cast).
pub const fn classify_period_interval_op(outer_cast_fn: u32, op_fn: u32) -> Option<(bool, bool)> {
    let (arg_is_second, neg) = match op_fn {
        FN_DATE_PL_INTERVAL | FN_TIMESTAMP_PL_INTERVAL | FN_TIMESTAMPTZ_PL_INTERVAL => {
            (false, false)
        }
        FN_DATE_MI_INTERVAL | FN_TIMESTAMP_MI_INTERVAL | FN_TIMESTAMPTZ_MI_INTERVAL => {
            (false, true)
        }
        FN_INTERVAL_PL_DATE | FN_INTERVAL_PL_TIMESTAMP | FN_INTERVAL_PL_TIMESTAMPTZ => {
            (true, false)
        }
        FN_DATE_PLI if outer_cast_fn == 0 => (false, false),
        FN_DATE_MII if outer_cast_fn == 0 => (false, true),
        FN_INTEGER_PL_DATE if outer_cast_fn == 0 => (true, false),
        _ => return None,
    };
    if outer_cast_fn != 0 {
        let ok_fn = if outer_cast_fn == FN_DATE_TIMESTAMP {
            matches!(
                op_fn,
                FN_DATE_PL_INTERVAL
                    | FN_DATE_MI_INTERVAL
                    | FN_INTERVAL_PL_DATE
                    | FN_TIMESTAMP_PL_INTERVAL
                    | FN_TIMESTAMP_MI_INTERVAL
                    | FN_INTERVAL_PL_TIMESTAMP
            )
        } else if outer_cast_fn == FN_DATE_TIMESTAMPTZ {
            matches!(
                op_fn,
                FN_TIMESTAMPTZ_PL_INTERVAL
                    | FN_TIMESTAMPTZ_MI_INTERVAL
                    | FN_INTERVAL_PL_TIMESTAMPTZ
            )
        } else {
            false
        };
        if !ok_fn {
            return None;
        }
    }
    Some((arg_is_second, neg))
}

/// True when `d` is a valid finite PG `DateADT` (`IS_VALID_DATE`).
#[inline]
pub(crate) const fn is_valid_pg_date(d: i32) -> bool {
    d >= PG_MIN_DATE && d < PG_END_DATE
}

/// Shifts a finite `DateADT` forward by 1 day, refusing infinity or overflow.
#[inline]
pub const fn date_plus_one(d: i32) -> Option<i32> {
    if d == PG_DATEVAL_NOBEGIN || d == PG_DATEVAL_NOEND || d >= i32::MAX - 1 {
        return None;
    }
    let next = d + 1;
    if is_valid_pg_date(next) {
        Some(next)
    } else {
        None
    }
}

/// Converts PG days since 2000-01-01 to proleptic Gregorian `(year, month 1..=12, day 1..=31)`.
///
/// Uses astronomical year numbering (`0` = 1 BC, `-4713` = 4714 BC), matching PG's
/// `timestamp2tm` / `j2date` internal `pg_tm` representation.
#[inline]
pub const fn pg_days_to_ymd(pg_days: i64) -> (i32, i32, i32) {
    // 2000-01-01 is 10957 days after 1970-01-01; Hinnant epoch is 0000-03-01 (+719468 from 1970-01-01).
    let z = pg_days + 730_425;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year as i32, m as i32, d as i32)
}

/// Converts astronomical proleptic Gregorian `(year, month 1..=12, day 1..=31)` to PG days since 2000-01-01.
#[inline]
pub const fn pg_ymd_to_days(year: i32, month: i32, day: i32) -> i64 {
    let y = (year as i64) - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let d = day as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 730_425
}

#[inline]
const fn is_leap_year(year: i32) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

#[inline]
const fn days_in_month(year: i32, month: i32) -> i32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

#[inline]
const fn checked_ts_add_days_usec(base_days: i64, usec_delta: i64) -> Option<i64> {
    let Some(day_us) = base_days.checked_mul(USECS_PER_DAY) else {
        return None;
    };
    let Some(ts) = day_us.checked_add(usec_delta) else {
        return None;
    };
    if ts < PG_MIN_TIMESTAMP || ts >= PG_END_TIMESTAMP {
        return None;
    }
    Some(ts)
}

#[inline]
const fn pg_ymd_usec_to_ts(year: i32, month: i32, day: i32, usec_of_day: i64) -> Option<i64> {
    checked_ts_add_days_usec(pg_ymd_to_days(year, month, day), usec_of_day)
}

/// Computes `(floor, next)` unit boundaries for a finite PG timestamp (`window.c::ts_unit_bounds`).
pub const fn ts_unit_bounds(ts: i64, grain: u8) -> Option<(i64, i64)> {
    if ts == PG_DT_NOBEGIN || ts == PG_DT_NOEND || ts < PG_MIN_TIMESTAMP || ts >= PG_END_TIMESTAMP {
        return None;
    }
    let q = ts.div_euclid(USECS_PER_DAY);
    if grain == GRAIN_DAY {
        let Some(floor) = q.checked_mul(USECS_PER_DAY) else {
            return None;
        };
        let Some(next) = (q + 1).checked_mul(USECS_PER_DAY) else {
            return None;
        };
        return Some((floor, next));
    }
    if grain == GRAIN_WEEK {
        let off = (q.rem_euclid(7) + 5) % 7;
        let w0 = q - off;
        if w0 < PG_MIN_TIMESTAMP / USECS_PER_DAY || w0 + 7 > i64::MAX / USECS_PER_DAY {
            return None;
        }
        return Some((w0 * USECS_PER_DAY, (w0 + 7) * USECS_PER_DAY));
    }
    let (mut y, mut m, _) = pg_days_to_ymd(q);
    if grain == GRAIN_YEAR {
        m = 1;
    } else if grain == GRAIN_QUARTER {
        m = ((m - 1) / 3) * 3 + 1;
    }
    let Some(floor) = pg_ymd_usec_to_ts(y, m, 1, 0) else {
        return None;
    };
    if grain == GRAIN_YEAR {
        y += 1;
    } else if grain == GRAIN_QUARTER {
        m += 3;
        if m > 12 {
            m = 1;
            y += 1;
        }
    } else {
        m += 1;
        if m > 12 {
            m = 1;
            y += 1;
        }
    }
    let Some(next) = pg_ymd_usec_to_ts(y, m, 1, 0) else {
        return None;
    };
    Some((floor, next))
}

/// Shifts a PG timestamp by an interval without overflowing (`window.c::sift_agg_shift_ts_safe`).
pub const fn shift_ts_safe(ts: i64, iv_month: i32, iv_day: i32, iv_time: i64) -> Option<i64> {
    if ts < PG_MIN_TIMESTAMP || ts >= PG_END_TIMESTAMP {
        return None;
    }
    let q = ts.div_euclid(USECS_PER_DAY);
    let rem = ts.rem_euclid(USECS_PER_DAY);
    let (mut year, mut mon, mut mday) = pg_days_to_ymd(q);
    if iv_month != 0 {
        let total_mon = (mon as i64) - 1 + (iv_month as i64);
        let yr_delta = total_mon.div_euclid(12);
        let new_yr = (year as i64) + yr_delta;
        if new_yr < -4713 || new_yr > 294_277 {
            return None;
        }
        mon = (total_mon - yr_delta * 12) as i32 + 1;
        year = new_yr as i32;
        if mday > 28 {
            let maxd = days_in_month(year, mon);
            if mday > maxd {
                mday = maxd;
            }
        }
    }
    let Some(base_ts) = pg_ymd_usec_to_ts(year, mon, mday, rem) else {
        return None;
    };
    let Some(t1) = checked_ts_add_days_usec(iv_day as i64, base_ts) else {
        return None;
    };
    let Some(t2) = t1.checked_add(iv_time) else {
        return None;
    };
    if t2 < PG_MIN_TIMESTAMP || t2 >= PG_END_TIMESTAMP {
        return None;
    }
    Some(t2)
}

/// True when `t` is `i64::MIN` or an exact UTC midnight on the 1st of a month.
#[inline]
pub const fn ts_is_month_start(t: i64) -> bool {
    if t == i64::MIN {
        return true;
    }
    if t < PG_MIN_TIMESTAMP || t >= PG_END_TIMESTAMP || (t % USECS_PER_DAY) != 0 {
        return false;
    }
    let (_, _, mday) = pg_days_to_ymd(t / USECS_PER_DAY);
    mday == 1
}

/// Result of unwrapping `ts::date OP date_rhs` (`window.c::unwrap_time_expr` 1-arg branch).
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct DateCastUnwrap {
    pub ok: bool,
    pub new_strat: i32,
    pub replace_rhs_with_date: bool,
    pub new_rhs_date: i32,
    pub has_hi: bool,
    pub hi_strat: i32,
    pub hi_date: i32,
}

const DATE_CAST_FAIL: DateCastUnwrap = DateCastUnwrap {
    ok: false,
    new_strat: 0,
    replace_rhs_with_date: false,
    new_rhs_date: 0,
    has_hi: false,
    hi_strat: 0,
    hi_date: 0,
};

/// Rewrites `(ts|tstz)::date OP rhs` into direct column bounds.
pub const fn unwrap_date_cast_bound(
    strat: i32,
    rhs_is_const: bool,
    rhs_is_null: bool,
    rhs_date: i32,
) -> DateCastUnwrap {
    if strat == BT_EQUAL {
        if !rhs_is_const || rhs_is_null {
            return DATE_CAST_FAIL;
        }
        let Some(next) = date_plus_one(rhs_date) else {
            return DATE_CAST_FAIL;
        };
        return DateCastUnwrap {
            ok: true,
            new_strat: BT_GREATER_EQUAL,
            has_hi: true,
            hi_strat: BT_LESS,
            hi_date: next,
            ..DATE_CAST_FAIL
        };
    }
    if strat == BT_LESS_EQUAL || strat == BT_GREATER {
        if !rhs_is_const {
            return DATE_CAST_FAIL;
        }
        let new_strat = if strat == BT_LESS_EQUAL {
            BT_LESS
        } else {
            BT_GREATER_EQUAL
        };
        if rhs_is_null {
            return DateCastUnwrap {
                ok: true,
                new_strat,
                ..DATE_CAST_FAIL
            };
        }
        let Some(next) = date_plus_one(rhs_date) else {
            return DATE_CAST_FAIL;
        };
        return DateCastUnwrap {
            ok: true,
            new_strat,
            replace_rhs_with_date: true,
            new_rhs_date: next,
            ..DATE_CAST_FAIL
        };
    }
    DateCastUnwrap {
        ok: true,
        new_strat: strat,
        ..DATE_CAST_FAIL
    }
}

/// Result of unwrapping `date_trunc(grain, col[, 'UTC']) OP ts_const`.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct DateTruncUnwrap {
    pub ok: bool,
    pub lo_val: i64,
    pub lo_strat: i32,
    pub has_hi: bool,
    pub hi_val: i64,
    pub hi_strat: i32,
}

/// Rewrites `date_trunc(grain, col[, 'UTC']) OP ts_const` into direct timestamp bounds.
pub const fn unwrap_date_trunc_bound(
    nargs: i32,
    var_type: u32,
    rc_type: u32,
    rc_val: i64,
    grain: u8,
    strat: i32,
    zone_is_utc: bool,
) -> DateTruncUnwrap {
    let fail = DateTruncUnwrap {
        ok: false,
        lo_val: 0,
        lo_strat: 0,
        has_hi: false,
        hi_val: 0,
        hi_strat: 0,
    };
    if rc_type != OID_TIMESTAMP && rc_type != OID_TIMESTAMPTZ {
        return fail;
    }
    let tz_flag = if nargs == 2 {
        if var_type == OID_TIMESTAMP && rc_type == OID_TIMESTAMP {
            0
        } else if var_type == OID_TIMESTAMPTZ && rc_type == OID_TIMESTAMPTZ {
            BOUND_UTC_ONLY
        } else {
            return fail;
        }
    } else if nargs == 3 {
        if var_type != OID_TIMESTAMPTZ || rc_type != OID_TIMESTAMPTZ || !zone_is_utc {
            return fail;
        }
        0
    } else {
        return fail;
    };
    let Some((t_floor, t_next)) = ts_unit_bounds(rc_val, grain) else {
        return fail;
    };
    if strat == BT_EQUAL {
        let (lo_ts, hi_ts) = if rc_val == t_floor {
            (t_floor, t_next)
        } else {
            (t_next, t_floor)
        };
        return DateTruncUnwrap {
            ok: true,
            lo_val: lo_ts,
            lo_strat: BT_GREATER_EQUAL | tz_flag,
            has_hi: true,
            hi_val: hi_ts,
            hi_strat: BT_LESS | tz_flag,
        };
    }
    let (bound, out_strat) = if strat == BT_GREATER_EQUAL {
        (
            if rc_val == t_floor { t_floor } else { t_next },
            BT_GREATER_EQUAL,
        )
    } else if strat == BT_GREATER {
        (t_next, BT_GREATER_EQUAL)
    } else if strat == BT_LESS {
        (if rc_val == t_floor { t_floor } else { t_next }, BT_LESS)
    } else {
        (t_next, BT_LESS)
    };
    DateTruncUnwrap {
        ok: true,
        lo_val: bound,
        lo_strat: out_strat | tz_flag,
        has_hi: false,
        hi_val: 0,
        hi_strat: 0,
    }
}

/// Converts one PG `RangeBound` into half-open `[lo, hi)` endpoint (`window.c::half_open_bound`).
pub(crate) const fn half_open_bound(
    is_date: bool,
    lower: bool,
    infinite: bool,
    inclusive: bool,
    val: i64,
) -> Option<i64> {
    if infinite {
        let v = if is_date {
            if lower {
                PG_DATEVAL_NOBEGIN as i64
            } else {
                PG_DATEVAL_NOEND as i64
            }
        } else if lower {
            PG_DT_NOBEGIN
        } else {
            PG_DT_NOEND
        };
        return Some(v);
    }
    if is_date {
        let d = val as i32;
        if d == PG_DATEVAL_NOBEGIN || d == PG_DATEVAL_NOEND {
            return None;
        }
        if inclusive == lower {
            return Some(val);
        }
        let Some(next) = date_plus_one(d) else {
            return None;
        };
        return Some(next as i64);
    }
    if val == PG_DT_NOBEGIN || val == PG_DT_NOEND {
        return None;
    }
    if inclusive == lower {
        return Some(val);
    }
    if val >= PG_END_TIMESTAMP {
        return None;
    }
    Some(val + 1)
}

/// Evaluates a deserialized date/timestamp range into half-open `[lo, hi)` bounds.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct RangeBoundsEval {
    pub ok: bool,
    pub is_empty: bool,
    pub lo: i64,
    pub lo_strat: i32,
    pub hi: i64,
    pub hi_strat: i32,
}

/// Evaluates `lower..upper` range bounds into `(lo, lo_strat, hi, hi_strat)`.
pub const fn eval_range_bounds(
    is_date: bool,
    empty: bool,
    lo_inf: bool,
    lo_inc: bool,
    lo_val: i64,
    hi_inf: bool,
    hi_inc: bool,
    hi_val: i64,
) -> RangeBoundsEval {
    if empty {
        return RangeBoundsEval {
            ok: true,
            is_empty: true,
            lo: 0,
            lo_strat: BT_GREATER_EQUAL,
            hi: 0,
            hi_strat: BT_LESS,
        };
    }
    let Some(lo) = half_open_bound(is_date, true, lo_inf, lo_inc, lo_val) else {
        return RangeBoundsEval {
            ok: false,
            is_empty: false,
            lo: 0,
            lo_strat: 0,
            hi: 0,
            hi_strat: 0,
        };
    };
    let Some(hi) = half_open_bound(is_date, false, hi_inf, hi_inc, hi_val) else {
        return RangeBoundsEval {
            ok: false,
            is_empty: false,
            lo: 0,
            lo_strat: 0,
            hi: 0,
            hi_strat: 0,
        };
    };
    let hi_strat = if hi_inf { BT_LESS_EQUAL } else { BT_LESS };
    RangeBoundsEval {
        ok: true,
        is_empty: false,
        lo,
        lo_strat: BT_GREATER_EQUAL,
        hi,
        hi_strat,
    }
}

/// Extracted bound constant for `windows_whole_units`.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct WindowBoundItem {
    pub is_const: bool,
    pub is_null: bool,
    pub btype: u32,
    pub val: i64,
    pub strat: i32,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
struct BoundTs {
    val: i64,
    hi_max: bool,
    empty: bool,
    known: bool,
}

impl BoundTs {
    const UNKNOWN: Self = Self {
        val: 0,
        hi_max: false,
        empty: false,
        known: false,
    };
    const EMPTY: Self = Self {
        val: 0,
        hi_max: false,
        empty: true,
        known: false,
    };
    const fn known(val: i64, hi_max: bool) -> Self {
        Self {
            val,
            hi_max,
            empty: false,
            known: true,
        }
    }
}

const fn const_bound_to_ts(coltype: u32, b: &WindowBoundItem, upper: bool) -> BoundTs {
    let base = b.strat & !BOUND_UTC_ONLY;
    if (b.strat & BOUND_UTC_ONLY) != 0 || !b.is_const {
        return BoundTs::UNKNOWN;
    }
    if b.is_null {
        return BoundTs::EMPTY;
    }
    let is_nobegin = if b.btype == OID_DATE {
        (b.val as i32) == PG_DATEVAL_NOBEGIN
    } else {
        b.val == PG_DT_NOBEGIN
    };
    if is_nobegin {
        return if base == BT_LESS {
            BoundTs::EMPTY
        } else {
            BoundTs::known(
                if base == BT_GREATER_EQUAL {
                    i64::MIN
                } else {
                    i64::MIN + 1
                },
                false,
            )
        };
    }
    let is_noend = if b.btype == OID_DATE {
        (b.val as i32) == PG_DATEVAL_NOEND
    } else {
        b.val == PG_DT_NOEND
    };
    if is_noend {
        if base == BT_GREATER {
            return BoundTs::EMPTY;
        }
        if coltype == OID_DATE && base != BT_LESS_EQUAL {
            return BoundTs::UNKNOWN;
        }
        return BoundTs::known(i64::MAX, upper && base == BT_LESS_EQUAL);
    }
    if coltype == OID_DATE {
        let day_bound = if b.btype == OID_DATE {
            let plus = if base == BT_GREATER || base == BT_LESS_EQUAL {
                1
            } else {
                0
            };
            (b.val as i32 as i64) + plus
        } else if b.btype == OID_TIMESTAMP {
            let fd = b.val.div_euclid(USECS_PER_DAY);
            if base == BT_GREATER || base == BT_LESS_EQUAL || b.val != fd * USECS_PER_DAY {
                fd + 1
            } else {
                fd
            }
        } else {
            return BoundTs::UNKNOWN;
        };
        let Some(us) = day_bound.checked_mul(USECS_PER_DAY) else {
            return BoundTs::UNKNOWN;
        };
        return BoundTs::known(us, false);
    }
    let plus1 = (!upper && base == BT_GREATER) || (upper && base == BT_LESS_EQUAL);
    let base_ts = if (coltype == OID_TIMESTAMP && b.btype == OID_TIMESTAMP)
        || (coltype == OID_TIMESTAMPTZ && b.btype == OID_TIMESTAMPTZ)
    {
        b.val
    } else if coltype == OID_TIMESTAMP && b.btype == OID_DATE {
        let Some(t) = (b.val as i32 as i64).checked_mul(USECS_PER_DAY) else {
            return BoundTs::UNKNOWN;
        };
        t
    } else {
        return BoundTs::UNKNOWN;
    };
    if plus1 && base_ts == i64::MAX {
        return BoundTs::UNKNOWN;
    }
    BoundTs::known(base_ts + if plus1 { 1 } else { 0 }, false)
}

/// Counts period windows whose known bounds do not align to whole calendar-month boundaries.
pub fn windows_partial_month_count(
    ranged: bool,
    nperiods: usize,
    nlo: usize,
    nhi: usize,
    time_type: u32,
    lo_bounds: &[WindowBoundItem],
    hi_bounds: &[WindowBoundItem],
) -> usize {
    if !ranged {
        return 0;
    }
    let np = nperiods.max(1);
    if lo_bounds.len() < np * nlo || hi_bounds.len() < np * nhi {
        return np;
    }
    let mut partial = 0usize;
    for pi in 0..np {
        let mut lo = i64::MIN;
        let mut hi = i64::MAX;
        let mut has_lo = false;
        let mut hi_max = true;
        let mut empty = false;
        let mut lo_known = true;
        let mut hi_known = true;
        for i in 0..nlo {
            if empty {
                break;
            }
            let r = const_bound_to_ts(time_type, &lo_bounds[pi * nlo + i], false);
            if r.empty {
                empty = true;
            } else if !r.known {
                lo_known = false;
            } else {
                has_lo |= r.val > i64::MIN;
                if r.val > lo {
                    lo = r.val;
                }
            }
        }
        for i in 0..nhi {
            if empty {
                break;
            }
            let r = const_bound_to_ts(time_type, &hi_bounds[pi * nhi + i], true);
            if r.empty {
                empty = true;
            } else if !r.known {
                hi_known = false;
            } else if !r.hi_max {
                hi = if hi_max { r.val } else { hi.min(r.val) };
                hi_max = false;
            }
        }
        if empty || (lo_known && hi_known && !hi_max && lo >= hi) {
            continue;
        }
        if (lo_known && has_lo && !ts_is_month_start(lo))
            || (hi_known && !hi_max && !ts_is_month_start(hi))
        {
            partial += 1;
        }
    }
    partial
}

/// Checks whether all period windows align to whole month boundaries (`window.c::sift_agg_scope_windows_whole_units`).
pub fn windows_whole_units(
    ranged: bool,
    grain: u8,
    nperiods: usize,
    nlo: usize,
    nhi: usize,
    time_type: u32,
    lo_bounds: &[WindowBoundItem],
    hi_bounds: &[WindowBoundItem],
) -> bool {
    if !ranged {
        return true;
    }
    if grain != GRAIN_MONTH && grain != GRAIN_QUARTER && grain != GRAIN_YEAR {
        return false;
    }
    windows_partial_month_count(ranged, nperiods, nlo, nhi, time_type, lo_bounds, hi_bounds) == 0
}

/// Validates and classifies a `date_trunc` month-group expression (`window.c::sift_agg_scope_month_group`).
pub const fn classify_month_group(
    nargs: i32,
    outer_is_date: bool,
    shifted: bool,
    func_res_type: u32,
    var_type: u32,
    cast_tz: bool,
    has_iv_var: bool,
    has_period_rel: bool,
    grain: u8,
) -> Option<(bool /* month_utc */, bool /* month_zoned */)> {
    if (nargs != 2 && nargs != 3)
        || (func_res_type != OID_TIMESTAMPTZ && func_res_type != OID_TIMESTAMP)
        || !time_type_ok(var_type)
    {
        return None;
    }
    if has_iv_var
        && (!has_period_rel
            || (grain != GRAIN_MONTH && grain != GRAIN_QUARTER && grain != GRAIN_YEAR))
    {
        return None;
    }
    let month_utc = nargs == 3 && !outer_is_date && !shifted;
    let month_zoned = if var_type == OID_DATE {
        (nargs == 3 && outer_is_date)
            || (shifted && !outer_is_date && func_res_type == OID_TIMESTAMPTZ)
    } else {
        func_res_type == OID_TIMESTAMPTZ || cast_tz
    };
    Some((month_utc, month_zoned))
}
