//! Pure-Rust inverse half-open time-expression bound algebra (`[lo, hi)`) mirroring
//! `src/agg/qual/time_bounds.c`.

use sift_abi::calendar::floor_div;
pub use sift_abi::pg::{DATEOID, TIMESTAMPOID};
use sift_abi::pg::{TIMESTAMPTZOID, USECS_PER_DAY, USECS_PER_SEC};

pub(crate) const USECS_PER_MINUTE: i64 = 60 * USECS_PER_SEC;
pub use sift_abi::pg::USECS_PER_HOUR;

pub const MIN_TIMESTAMP: i64 = -211_813_488_000_000_000;
pub const END_TIMESTAMP: i64 = 9_223_371_331_200_000_000;

pub(crate) const TB_DATE_MIN: i64 = -2_451_545;
pub(crate) const TB_DATE_MAX: i64 = 2_145_031_948;
pub(crate) const TB_DATE_TS_MAX: i64 = 106_751_982;

pub const BT_LESS: i32 = 1;
pub(crate) const BT_LESS_EQUAL: i32 = 2;
pub const BT_EQUAL: i32 = 3;
pub const BT_GREATER_EQUAL: i32 = 4;
pub const BT_GREATER: i32 = 5;

/// Half-open `[lo, hi)` time interval with optional non-raising domain proof `[safe_lo, safe_hi]`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TimeInterval {
    pub typ: u32,
    pub empty: bool,
    pub has_lo: bool,
    pub has_hi: bool,
    pub lo: i64,
    pub hi: i64,
    pub exact: bool,
    pub tz_dependent: bool,
    pub may_raise: bool,
    pub safe_allow_inf: bool,
    pub safe_lo: i64,
    pub safe_hi: i64,
}

/// Lookup result for `date_trunc` unit step and safe lower margin.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct TruncUnitStep {
    pub month: i32,
    pub day: i32,
    pub time: i64,
    pub margin_lo: i64,
}

#[inline]
pub(crate) const fn time_not_finite(t: u32, v: i64) -> bool {
    if t == DATEOID {
        v == i32::MIN as i64 || v == i32::MAX as i64
    } else {
        v == i64::MIN || v == i64::MAX
    }
}

#[inline]
pub(crate) const fn ceil_div_i64(a: i64, b: i64) -> i64 {
    let q = a / b;
    let r = a % b;
    if r > 0 { q + 1 } else { q }
}

#[inline]
pub fn safe_intersect(ti: &mut TimeInterval, slo: i64, shi: i64, allow_inf: bool) {
    if !ti.may_raise {
        ti.may_raise = true;
        ti.safe_lo = slo;
        ti.safe_hi = shi;
        ti.safe_allow_inf = allow_inf;
        return;
    }
    ti.safe_lo = ti.safe_lo.max(slo);
    ti.safe_hi = ti.safe_hi.min(shi);
    ti.safe_allow_inf &= allow_inf;
}

/// Parses a `float4`/`float8` year constant into `(floor_year, has_frac)`.
pub fn parse_year_f64(d: f64) -> Option<(i64, bool)> {
    if !d.is_finite() || !(-1e9..=1e9).contains(&d) {
        return None;
    }
    let fl = d.floor();
    Some((fl as i64, fl != d))
}

/// Parses a `numeric_out` decimal string into `(floor_year, has_frac)`.
pub fn parse_year_numeric_str(s: &str) -> Option<(i64, bool)> {
    if s == "NaN" || s.contains("Infinity") {
        return None;
    }
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut neg = false;
    if i < bytes.len() && bytes[i] == b'-' {
        neg = true;
        i += 1;
    } else if i < bytes.len() && bytes[i] == b'+' {
        i += 1;
    }
    if i >= bytes.len() || !bytes[i].is_ascii_digit() {
        return None;
    }
    let mut rest = &bytes[i..];
    let int_n = rest.iter().take_while(|b| b.is_ascii_digit()).count();
    let mut acc = 0i64;
    for &b in &rest[..int_n] {
        if acc < 100_000_000 {
            acc = acc * 10 + i64::from(b - b'0');
        }
    }
    rest = &rest[int_n..];
    let mut frac = false;
    if let Some(after_dot) = rest.strip_prefix(b".") {
        let frac_n = after_dot.iter().take_while(|b| b.is_ascii_digit()).count();
        frac = after_dot[..frac_n].iter().any(|&b| b != b'0');
        rest = &after_dot[frac_n..];
    }
    if !rest.is_empty() {
        return None;
    }
    if neg {
        acc = -acc;
        if frac {
            acc -= 1;
        }
    }
    Some((acc, frac))
}

/// Outcome of `extract_year_plan`: either empty interval or year bounds `(ylo, yhi)`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ExtractYearPlan {
    Empty,
    Bounds {
        has_lo: bool,
        ylo: i64,
        has_hi: bool,
        yhi: i64,
    },
}

/// Computes year-level bounds for `EXTRACT(YEAR FROM x) <op> year_const`.
pub fn extract_year_plan(
    arg_type: u32,
    strat: i32,
    y: i64,
    has_frac: bool,
) -> Option<ExtractYearPlan> {
    let max_y = if arg_type == DATEOID {
        5_874_897
    } else {
        294_276
    };
    match strat {
        BT_EQUAL => {
            if has_frac || y == 0 || y > max_y {
                return Some(ExtractYearPlan::Empty);
            }
            if y < 1 || y >= max_y {
                return None;
            }
            Some(ExtractYearPlan::Bounds {
                has_lo: true,
                ylo: y,
                has_hi: true,
                yhi: y + 1,
            })
        }
        BT_GREATER_EQUAL | BT_GREATER => {
            let ylo = if strat == BT_GREATER || has_frac {
                y + 1
            } else {
                y
            };
            if ylo < 1 || ylo > max_y {
                return None;
            }
            Some(ExtractYearPlan::Bounds {
                has_lo: true,
                ylo,
                has_hi: false,
                yhi: 0,
            })
        }
        BT_LESS | BT_LESS_EQUAL => {
            let yhi = if strat == BT_LESS_EQUAL || has_frac {
                y + 1
            } else {
                y
            };
            if yhi < 1 || yhi > max_y {
                return None;
            }
            Some(ExtractYearPlan::Bounds {
                has_lo: false,
                ylo: 0,
                has_hi: true,
                yhi,
            })
        }
        _ => None,
    }
}

/// Looks up `(month, day, time, margin_lo)` for a case-insensitive `date_trunc` unit name.
pub fn trunc_unit_step(unit: &str) -> Option<TruncUnitStep> {
    let (month, day, time, margin_days) = match unit.to_ascii_lowercase().as_str() {
        "microsecond" | "microseconds" => (0, 0, 1, 2),
        "millisecond" | "milliseconds" => (0, 0, 1000, 2),
        "second" | "seconds" => (0, 0, USECS_PER_SEC, 2),
        "minute" | "minutes" => (0, 0, USECS_PER_MINUTE, 2),
        "hour" | "hours" => (0, 0, USECS_PER_HOUR, 2),
        "day" | "days" => (0, 1, 0, 2),
        "week" | "weeks" => (0, 7, 0, 14),
        "month" | "months" => (1, 0, 0, 40),
        "quarter" | "quarters" => (3, 0, 0, 100),
        "year" | "years" => (12, 0, 0, 400),
        "decade" | "decades" => (120, 0, 0, 4_000),
        "century" | "centuries" => (1_200, 0, 0, 40_000),
        "millennium" | "millennia" => (12_000, 0, 0, 400_000),
        _ => return None,
    };
    Some(TruncUnitStep {
        month,
        day,
        time,
        margin_lo: margin_days * USECS_PER_DAY,
    })
}

/// Computes `margin_hi` for `peel_date_trunc`.
#[inline]
pub const fn trunc_margin_hi(is_tz: bool, month: i32, day: i32, time: i64) -> i64 {
    let base = (if is_tz { 2 } else { 1 }) * USECS_PER_DAY;
    if month > 0 {
        base + (month as i64) * 32 * USECS_PER_DAY
    } else {
        base + (day as i64) * USECS_PER_DAY + time
    }
}

/// Initializes a `TimeInterval` for a direct comparison `lhs <strat> k`.
pub fn init_op_interval(typ: u32, strat: i32, k: i64) -> Option<TimeInterval> {
    let mut ti = TimeInterval {
        typ,
        exact: true,
        ..TimeInterval::default()
    };
    match strat {
        BT_EQUAL => {
            ti.has_lo = true;
            ti.has_hi = true;
            ti.lo = k;
            ti.hi = k.checked_add(1)?;
        }
        BT_GREATER_EQUAL => {
            ti.has_lo = true;
            ti.lo = k;
        }
        BT_GREATER => {
            ti.has_lo = true;
            ti.lo = k.checked_add(1)?;
        }
        BT_LESS => {
            ti.has_hi = true;
            ti.hi = k;
        }
        BT_LESS_EQUAL => {
            ti.has_hi = true;
            ti.hi = k.checked_add(1)?;
        }
        _ => return None,
    }
    Some(ti)
}

/// Peels a `timestamp::date` cast from `ti` (converting `TIMESTAMPOID -> DATEOID`).
pub fn peel_cast_ts_to_date(ti: &mut TimeInterval) {
    if ti.may_raise {
        ti.safe_lo = TB_DATE_MIN.max(ceil_div_i64(ti.safe_lo, USECS_PER_DAY));
        ti.safe_hi = TB_DATE_TS_MAX.min(floor_div(ti.safe_hi, USECS_PER_DAY));
    } else {
        safe_intersect(ti, TB_DATE_MIN, TB_DATE_TS_MAX, true);
    }
    if !ti.empty {
        if ti.has_lo {
            ti.lo = ceil_div_i64(ti.lo, USECS_PER_DAY);
        }
        if ti.has_hi {
            ti.hi = ceil_div_i64(ti.hi, USECS_PER_DAY);
        }
        if ti.has_lo && ti.has_hi && ti.lo >= ti.hi {
            ti.empty = true;
        }
    }
    ti.typ = DATEOID;
}

/// Peels `date +/- int4` shift from `ti`.
pub fn peel_shift_date(ti: &mut TimeInterval, delta_days: i32, is_sub: bool) -> bool {
    let delta = i64::from(delta_days) * if is_sub { -1 } else { 1 };
    let slo = TB_DATE_MIN.max(TB_DATE_MIN - delta);
    let shi = TB_DATE_MAX.min(TB_DATE_MAX - delta);
    if slo > shi {
        return false;
    }
    if ti.may_raise {
        ti.safe_lo -= delta;
        ti.safe_hi -= delta;
    }
    safe_intersect(ti, slo, shi, true);
    if !ti.empty {
        if ti.has_lo {
            ti.lo -= delta;
            if ti.lo < TB_DATE_MIN || ti.lo > TB_DATE_MAX + 1 {
                return false;
            }
        }
        if ti.has_hi {
            ti.hi -= delta;
            if ti.hi < TB_DATE_MIN || ti.hi > TB_DATE_MAX + 1 {
                return false;
            }
        }
    }
    true
}

/// Peels `timestamp/timestamptz +/- interval` shift from `ti`.
pub fn peel_shift_ts(ti: &mut TimeInterval, month: i32, day: i32, time: i64, is_sub: bool) -> bool {
    if month != 0 || (ti.typ == TIMESTAMPTZOID && day != 0) {
        return false;
    }
    let Some(day_us) = i64::from(day).checked_mul(USECS_PER_DAY) else {
        return false;
    };
    let Some(mut delta) = day_us.checked_add(time) else {
        return false;
    };
    if is_sub {
        let Some(neg) = delta.checked_neg() else {
            return false;
        };
        delta = neg;
    }
    let mut slo = MIN_TIMESTAMP;
    let mut shi = END_TIMESTAMP - 1;
    match MIN_TIMESTAMP.checked_sub(delta) {
        Some(tmp) => slo = slo.max(tmp),
        None if delta < 0 => return false,
        None => {}
    }
    match (END_TIMESTAMP - 1).checked_sub(delta) {
        Some(tmp) => shi = shi.min(tmp),
        None if delta > 0 => return false,
        None => {}
    }
    if slo > shi {
        return false;
    }
    if ti.may_raise {
        let (Some(nlo), Some(nhi)) = (ti.safe_lo.checked_sub(delta), ti.safe_hi.checked_sub(delta))
        else {
            return false;
        };
        ti.safe_lo = nlo;
        ti.safe_hi = nhi;
    }
    safe_intersect(ti, slo, shi, true);
    if !ti.empty {
        if ti.has_lo {
            let Some(v) = ti.lo.checked_sub(delta) else {
                return false;
            };
            if !(MIN_TIMESTAMP..=END_TIMESTAMP).contains(&v) {
                return false;
            }
            ti.lo = v;
        }
        if ti.has_hi {
            let Some(v) = ti.hi.checked_sub(delta) else {
                return false;
            };
            if !(MIN_TIMESTAMP..=END_TIMESTAMP).contains(&v) {
                return false;
            }
            ti.hi = v;
        }
    }
    true
}

/// Checks whether a granule/part zone `[zmin, zmax]` is guaranteed not to raise (`sift_agg_time_bound_zone_safe`).
#[inline]
pub const fn time_bound_zone_safe(
    vartype: u32,
    may_raise: bool,
    safe_allow_inf: bool,
    safe_lo: i64,
    safe_hi: i64,
    zmin: i64,
    zmax: i64,
) -> bool {
    if !may_raise {
        return true;
    }
    if zmin == zmax && safe_allow_inf && time_not_finite(vartype, zmin) {
        return true;
    }
    zmin >= safe_lo && zmax <= safe_hi
}
