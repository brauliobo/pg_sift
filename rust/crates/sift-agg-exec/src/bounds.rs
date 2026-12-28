//! Safe integer, date, timestamp, and interval range algebra (`#![forbid(unsafe_code)]`).
//!

use sift_abi::pg::DATEOID;
use sift_abi::pg::INT2OID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::INT8OID;
use sift_abi::pg::TIMESTAMPOID;
use sift_abi::pg::TIMESTAMPTZOID;
use sift_abi::pg::USECS_PER_DAY;
const DATETIME_MIN_JULIAN: i32 = 0;
const POSTGRES_EPOCH_JDATE: i32 = 2_451_545;
const DATE_END_JULIAN: i32 = 2_147_483_494;
const TIMESTAMP_END_JULIAN: i32 = 109_203_528;
const MIN_TIMESTAMP: i64 = -211_813_488_000_000_000;
const END_TIMESTAMP: i64 = 9_223_371_331_200_000_000;

const BT_LT: i32 = 1;
const BT_LE: i32 = 2;
const BT_EQ: i32 = 3;
const BT_GE: i32 = 4;
const BT_GT: i32 = 5;

/// Parses a PostgreSQL builtin integer operator name (`int{2,4,8}{,2,4,8}<op>`).
/// Returns `(widest_max, op_code)` where `widest_max == 0` means not an integer operator.
#[must_use]
pub fn int_op_parse(s: &[u8]) -> (i64, i32) {
    if s.len() < 4 || &s[..3] != b"int" {
        return (0, 0);
    }
    let mut w = 0usize;
    let mut widest = b'2';
    while 3 + w < s.len() && matches!(s[3 + w], b'2' | b'4' | b'8') {
        if s[3 + w] > widest {
            widest = s[3 + w];
        }
        w += 1;
    }
    if !(1..=2).contains(&w) {
        return (0, 0);
    }
    let op = match &s[3 + w..] {
        b"pl" => 1,
        b"mi" => 2,
        b"mul" => 3,
        b"div" => 4,
        b"mod" => 5,
        b"um" => 6,
        b"abs" => 7,
        b"lt" => 8,
        b"le" => 9,
        b"gt" => 10,
        b"ge" => 11,
        b"eq" => 12,
        _ => 0,
    };
    let max_val = match widest {
        b'8' => i64::MAX,
        b'4' => i64::from(i32::MAX),
        _ => i64::from(i16::MAX),
    };
    (max_val, op)
}

/// Computes signed 64-bit interval bounds for an integer op (`1=pl,2=mi,3=mul,4=div,6=um,7=abs`).
#[must_use]
pub fn int_op_range(
    op: i32,
    a_lo: i64,
    a_hi: i64,
    b_lo: i64,
    b_hi: i64,
    same_nonvolatile: bool,
) -> Option<(i64, i64)> {
    match op {
        6 => (a_lo != i64::MIN).then(|| (-a_hi, -a_lo)),
        7 => (a_lo != i64::MIN).then(|| {
            let lo = if a_lo > 0 {
                a_lo
            } else if a_hi < 0 {
                -a_hi
            } else {
                0
            };
            (lo, (-a_lo).max(a_hi))
        }),
        1 => a_lo.checked_add(b_lo).zip(a_hi.checked_add(b_hi)),
        2 => {
            if same_nonvolatile {
                Some((0, 0))
            } else {
                a_lo.checked_sub(b_hi).zip(a_hi.checked_sub(b_lo))
            }
        }
        4 => {
            if (b_lo <= 0 && b_hi >= 0) || (a_lo == i64::MIN && b_lo <= -1 && b_hi >= -1) {
                None
            } else {
                let p = [a_lo / b_lo, a_lo / b_hi, a_hi / b_lo, a_hi / b_hi];
                let lo = p[0].min(p[1]).min(p[2].min(p[3]));
                let hi = p[0].max(p[1]).max(p[2].max(p[3]));
                Some((lo, hi))
            }
        }
        3 => {
            let p0 = a_lo.checked_mul(b_lo)?;
            let p1 = a_lo.checked_mul(b_hi)?;
            let p2 = a_hi.checked_mul(b_lo)?;
            let p3 = a_hi.checked_mul(b_hi)?;
            Some((p0.min(p1).min(p2.min(p3)), p0.max(p1).max(p2.max(p3))))
        }
        _ => None,
    }
}

/// Returns full domain bounds for `INT2OID`/`INT4OID`/`INT8OID`.
#[inline]
#[must_use]
pub const fn int_type_range(oid: u32) -> Option<(i64, i64)> {
    match oid {
        INT2OID => Some((i16::MIN as i64, i16::MAX as i64)),
        INT4OID => Some((i32::MIN as i64, i32::MAX as i64)),
        INT8OID => Some((i64::MIN, i64::MAX)),
        _ => None,
    }
}

/// Narrows `[r_lo, r_hi]` by integer comparison `op` (`8=lt, 9=le, 10=gt, 11=ge, 12=eq`).
#[inline]
pub fn int_narrow_by(op: i32, right: bool, b_lo: i64, b_hi: i64, r_lo: &mut i64, r_hi: &mut i64) {
    let lt = op == if right { 10 } else { 8 };
    let le = op == if right { 11 } else { 9 };
    let gt = op == if right { 8 } else { 10 };
    let ge = op == if right { 9 } else { 11 };
    let eq = op == 12;
    if lt || eq || le {
        let cap = if lt && b_lo > i64::MIN {
            b_lo - 1
        } else {
            b_lo
        };
        *r_hi = (*r_hi).min(cap);
    }
    if gt || eq || ge {
        let flr = if gt && b_hi < i64::MAX {
            b_hi + 1
        } else {
            b_hi
        };
        *r_lo = (*r_lo).max(flr);
    }
}

/// Validates ISO `YYYY-MM-DD` bytes and returns PostgreSQL `DateADT` (`date2j - POSTGRES_EPOCH_JDATE`).
#[must_use]
pub fn parse_iso_date(s: &[u8]) -> Option<i32> {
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
    let (yy, mm) = if m > 2 {
        (y + 4800, m + 1)
    } else {
        (y + 4799, m + 13)
    };
    let century = yy / 100;
    let julian = yy * 365 + yy / 4 - century + century / 4 + (mm * 7834) / 256 + d - 32167;
    Some(julian - POSTGRES_EPOCH_JDATE)
}

/// Maps `extract(field from date)` field name to `(lo, hi, null_on_inf)`.
#[must_use]
pub fn extract_date_field(name: &str) -> Option<(i64, i64, bool)> {
    const FIELDS: [(&str, i64, i64, bool); 12] = [
        ("month", 1, 12, true),
        ("day", 1, 31, true),
        ("doy", 1, 366, true),
        ("dow", 0, 6, true),
        ("isodow", 1, 7, true),
        ("quarter", 1, 4, true),
        ("week", 1, 53, true),
        ("year", -4713, 5_874_897, false),
        ("isoyear", -4713, 5_874_897, false),
        ("decade", -472, 587_489, false),
        ("century", -48, 58_749, false),
        ("millennium", -5, 5_875, false),
    ];
    for &(fname, lo, hi, noi) in &FIELDS {
        if name.eq_ignore_ascii_case(fname) {
            return Some((lo, hi, noi));
        }
    }
    None
}

/// Maps `date_trunc` unit name to maximum backward day shift (`-1` if unrecognized).
#[must_use]
pub fn trunc_unit_back_days(name: &str) -> i32 {
    let lower = name.to_ascii_lowercase();
    match lower.as_str() {
        "microsecond" | "microseconds" | "millisecond" | "milliseconds" | "second" | "seconds"
        | "minute" | "minutes" | "hour" | "hours" | "day" | "days" => 1,
        "week" | "weeks" => 7,
        "month" | "months" => 31,
        "quarter" | "quarters" => 92,
        "year" | "years" => 366,
        "decade" | "decades" | "century" | "centuries" | "millennium" | "millennia" => 366_002,
        _ => -1,
    }
}

/// Computes conservative `(min_days, max_days)` bounds for a finite PostgreSQL `Interval`.
#[must_use]
pub fn interval_day_bounds(month: i32, day: i32, time_us: i64) -> Option<(i64, i64)> {
    let td = time_us / USECS_PER_DAY;
    if !(-1_000_000..=1_000_000).contains(&month)
        || !(-30_000_000..=30_000_000).contains(&day)
        || !(-30_000_000..=30_000_000).contains(&td)
    {
        return None;
    }
    let m = i64::from(month);
    let m_lo = if month >= 0 { m * 28 } else { m * 31 };
    let m_hi = if month >= 0 { m * 31 } else { m * 28 };
    let md_lo = m_lo + i64::from(day);
    let md_hi = m_hi + i64::from(day);
    let mdt_lo = md_lo + td - i64::from(time_us % USECS_PER_DAY < 0);
    let mdt_hi = md_hi + td + i64::from(time_us % USECS_PER_DAY > 0);
    let lo = 0i64.min(m_lo).min(md_lo).min(mdt_lo);
    let hi = 0i64.max(m_hi).max(md_hi).max(mdt_hi);
    Some((lo, hi))
}

/// Checks whether a `DateADT` or `Timestamp` value lies inside the safe non-extreme calendar window.
#[must_use]
pub const fn date_or_ts_safe(typid: u32, val: i64, check_hi: bool) -> bool {
    if typid == DATEOID {
        let d = val as i32;
        if d == i32::MIN || d == i32::MAX {
            return false;
        }
        let max_d = (TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE - 1) - 366_002;
        d >= -2_451_545 + 366_002 && (!check_hi || d <= max_d)
    } else if typid == TIMESTAMPOID || typid == TIMESTAMPTZOID {
        if val == i64::MIN || val == i64::MAX {
            return false;
        }
        let pad = 366_002i64 * USECS_PER_DAY;
        val >= MIN_TIMESTAMP + pad && (!check_hi || val <= (END_TIMESTAMP - 1) - pad)
    } else {
        false
    }
}

#[derive(Debug)]
pub struct DateApplyStratArgs<'a0, 'a1, 'a2, 'a3> {
    pub strat: i32,
    pub blo: i32,
    pub bhi: i32,
    pub has_nb: bool,
    pub has_ne: bool,
    pub no_lo_inf: &'a0 mut bool,
    pub no_hi_inf: &'a1 mut bool,
    pub dlo: &'a2 mut i32,
    pub dhi: &'a3 mut i32,
}
/// Applies a B-tree comparison strategy to date bounds (`date_in_range_depth`).
pub fn date_apply_strat(
    DateApplyStratArgs {
        strat,
        blo,
        bhi,
        has_nb,
        has_ne,
        no_lo_inf,
        no_hi_inf,
        dlo,
        dhi,
    }: DateApplyStratArgs<'_, '_, '_, '_>,
) {
    if strat == BT_EQ {
        if !has_nb {
            *no_lo_inf = true;
            *dlo = (*dlo).max(blo);
        }
        if !has_ne {
            *no_hi_inf = true;
            *dhi = (*dhi).min(bhi);
        }
    }
    if strat == BT_GE || strat == BT_GT {
        if !has_nb {
            *no_lo_inf = true;
            if strat != BT_GT || blo < i32::MAX {
                *dlo = (*dlo).max(blo + i32::from(strat == BT_GT));
            }
        } else if strat == BT_GT && !has_ne {
            *no_lo_inf = true;
        }
    }
    if strat == BT_LE || strat == BT_LT {
        if !has_ne {
            *no_hi_inf = true;
            if strat != BT_LT || bhi > i32::MIN {
                *dhi = (*dhi).min(bhi - i32::from(strat == BT_LT));
            }
        } else if strat == BT_LT && !has_nb {
            *no_hi_inf = true;
        }
    }
}

/// Applies a B-tree comparison strategy to timestamp bounds (`agg_time_in_range`).
pub fn ts_apply_strat(
    strat: i32,
    ts: i64,
    no_lo_inf: &mut bool,
    no_hi_inf: &mut bool,
    vlo: &mut i64,
    vhi: &mut i64,
) {
    if ts == i64::MIN || ts == i64::MAX {
        let is_nb = ts == i64::MIN;
        let is_ne = ts == i64::MAX;
        if (strat == BT_GT && is_nb) || (strat == BT_GE && !is_nb) {
            *no_lo_inf = true;
        }
        if (strat == BT_LT && is_ne) || (strat == BT_LE && !is_ne) {
            *no_hi_inf = true;
        }
        return;
    }
    if strat == BT_EQ || strat == BT_GE || strat == BT_GT {
        *no_lo_inf = true;
        if strat != BT_GT || ts < i64::MAX {
            *vlo = (*vlo).max(ts + i64::from(strat == BT_GT));
        }
    }
    if strat == BT_EQ || strat == BT_LE || strat == BT_LT {
        *no_hi_inf = true;
        if strat != BT_LT || ts > i64::MIN {
            *vhi = (*vhi).min(ts - i64::from(strat == BT_LT));
        }
    }
}

/// Computes safe `(lo, hi)` date window for `date + int` / `date - int` (`agg_date_op_safe`).
#[must_use]
pub fn date_pli_window(is_mii: bool, delta_i32: i32) -> Option<(i32, i32)> {
    let min_d = i64::from(DATETIME_MIN_JULIAN - POSTGRES_EPOCH_JDATE);
    let max_d = i64::from(DATE_END_JULIAN - POSTGRES_EPOCH_JDATE - 1);
    let delta = if is_mii {
        -i64::from(delta_i32)
    } else {
        i64::from(delta_i32)
    };
    let lo = min_d.max(min_d - delta);
    let hi = max_d.min(max_d - delta);
    (lo <= hi).then_some((lo as i32, hi as i32))
}
