//! Pure safe-Rust interval/span arithmetic, date/timestamp bound normalization,
//! multi-arm CASE span splitting, and period label validation shared by
//! `src/agg/scope/{periods.c,periods_case.c,cover.c}`.

use crate::scope_plan::BOUND_FLAG_UTC_ONLY;
use crate::scope_plan::BT_LESS_EQUAL;
use crate::scope_plan::OID_BOOL;
use crate::scope_plan::OID_DATE;
use crate::scope_plan::OID_INT2;
use crate::scope_plan::OID_INT4;
use crate::scope_plan::OID_INT8;
use crate::scope_plan::OID_JSON;
use crate::scope_plan::OID_JSONB;
use crate::scope_plan::OID_TEXT;
use crate::scope_plan::OID_TIMESTAMP;
use crate::scope_plan::OID_TIMESTAMPTZ;
use crate::scope_plan::OID_UNKNOWN;
use crate::scope_plan::OID_UUID;
use crate::scope_plan::OID_VARCHAR;

/// PostgreSQL date/timestamp epoch and finite range constants.
pub const PG_DATE_NOBEGIN: i32 = i32::MIN;
pub const PG_DATE_NOEND: i32 = i32::MAX;
pub const PG_TS_NOBEGIN: i64 = i64::MIN;
pub const PG_TS_NOEND: i64 = i64::MAX;
pub const PG_USECS_PER_DAY: i64 = 86_400_000_000;
pub(crate) const PG_POSTGRES_EPOCH_JDATE: i32 = 2_451_545;
pub(crate) const PG_DATE_END_JULIAN: i32 = 2_147_483_494;
pub const PG_MIN_TIMESTAMP: i64 = -211_813_488_000_000_000;
pub const PG_END_TIMESTAMP: i64 = 9_223_371_331_200_000_000;

/// One endpoint of a time-leaf interval.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TimeBound {
    pub has: bool,
    pub strict: bool,
    pub val: i64,
}

/// Closed/open/half-open interval of a `DATE`, `TIMESTAMP`, or `TIMESTAMPTZ` column.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TimeSpan {
    pub lo: TimeBound,
    pub hi: TimeBound,
    pub empty: bool,
}

/// Result of normalizing a [`TimeSpan`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpanNorm {
    Invalid = 0,
    Ok = 1,
    Empty = 2,
}

/// Matches PostgreSQL's `IS_VALID_DATE(d)`.
pub const fn is_valid_date(d: i32) -> bool {
    let min_d = -PG_POSTGRES_EPOCH_JDATE;
    let max_d = PG_DATE_END_JULIAN - PG_POSTGRES_EPOCH_JDATE;
    d >= min_d && d < max_d
}

/// Matches `bound_finite` in `periods_case.c`.
pub const fn bound_finite(time_type: u32, val: i64) -> bool {
    if time_type == OID_DATE {
        let d = val as i32;
        d != PG_DATE_NOBEGIN && d != PG_DATE_NOEND
    } else if time_type == OID_TIMESTAMP || time_type == OID_TIMESTAMPTZ {
        val != PG_TS_NOBEGIN && val != PG_TS_NOEND
    } else {
        false
    }
}

/// Matches `step_bound` in `periods_case.c`.
pub const fn step_bound(time_type: u32, val: i64, delta: i32) -> Option<i64> {
    if time_type == OID_DATE {
        let d = val as i32;
        let ok = if delta < 0 {
            d > i32::MIN + 1 && is_valid_date(d - 1)
        } else {
            d < i32::MAX - 1 && is_valid_date(d + 1)
        };
        if ok { Some((d + delta) as i64) } else { None }
    } else {
        let ok = if delta < 0 {
            val > PG_MIN_TIMESTAMP
        } else {
            val < PG_END_TIMESTAMP - 1
        };
        if ok { Some(val + delta as i64) } else { None }
    }
}

/// Orders two time values of `time_type` (`DATE` compares as `i32`, timestamps as `i64`).
pub(crate) const fn cmp_time(time_type: u32, a: i64, b: i64) -> i32 {
    if time_type == OID_DATE {
        let x = a as i32;
        let y = b as i32;
        if x < y {
            -1
        } else if x > y {
            1
        } else {
            0
        }
    } else if a < b {
        -1
    } else if a > b {
        1
    } else {
        0
    }
}

/// Matches `sift_agg_scope_norm_span`: 1 ok, 2 empty, 0 invalid.
pub fn norm_span(input: TimeSpan, time_type: u32) -> (SpanNorm, TimeSpan) {
    let mut out = input;
    if input.empty {
        return (SpanNorm::Empty, out);
    }
    if (!input.lo.has && !input.hi.has)
        || (input.lo.has && !bound_finite(time_type, input.lo.val))
        || (input.hi.has && !bound_finite(time_type, input.hi.val))
    {
        return (SpanNorm::Invalid, out);
    }
    if out.lo.has && out.lo.strict {
        let Some(next) = step_bound(time_type, out.lo.val, 1) else {
            out.lo.strict = false;
            return (SpanNorm::Invalid, out);
        };
        out.lo.val = next;
        out.lo.strict = false;
    }
    if out.hi.has && out.hi.strict {
        let Some(prev) = step_bound(time_type, out.hi.val, -1) else {
            out.hi.strict = false;
            return (SpanNorm::Invalid, out);
        };
        out.hi.val = prev;
        out.hi.strict = false;
    }
    if out.lo.has && out.hi.has {
        let c = cmp_time(time_type, out.lo.val, out.hi.val);
        if !(c < 0 || (c == 0 && !out.lo.strict && !out.hi.strict)) {
            out.empty = true;
            return (SpanNorm::Empty, out);
        }
    }
    (SpanNorm::Ok, out)
}

/// Matches `span_nonempty` in `periods_case.c`.
pub const fn span_nonempty(s: TimeSpan, time_type: u32) -> bool {
    if s.empty || !s.lo.has || !s.hi.has {
        return !s.empty;
    }
    let c = cmp_time(time_type, s.lo.val, s.hi.val);
    c < 0 || (c == 0 && !s.lo.strict && !s.hi.strict)
}

/// Matches `before` in `periods.c`: `a` ends strictly before `b` begins.
pub const fn span_before(a: TimeSpan, b: TimeSpan, time_type: u32) -> bool {
    if !a.hi.has || !b.lo.has {
        return false;
    }
    let c = cmp_time(time_type, a.hi.val, b.lo.val);
    c < 0 || (c == 0 && (a.hi.strict || b.lo.strict))
}

/// Matches `all_above` in `periods.c`.
pub(crate) const fn span_all_above(s: TimeSpan, c_val: i64, strict: bool, time_type: u32) -> bool {
    if !s.lo.has {
        return false;
    }
    let r = cmp_time(time_type, s.lo.val, c_val);
    r > 0 || (r == 0 && (!strict || s.lo.strict))
}

/// Matches `all_below` in `periods.c`.
pub(crate) const fn span_all_below(s: TimeSpan, c_val: i64, strict: bool, time_type: u32) -> bool {
    if !s.hi.has {
        return false;
    }
    let r = cmp_time(time_type, s.hi.val, c_val);
    r < 0 || (r == 0 && (!strict || s.hi.strict))
}

/// Matches `span_contains` in `periods.c`.
pub const fn span_contains(outer: TimeSpan, inner: TimeSpan, time_type: u32) -> bool {
    (!outer.lo.has || span_all_above(inner, outer.lo.val, outer.lo.strict, time_type))
        && (!outer.hi.has || span_all_below(inner, outer.hi.val, outer.hi.strict, time_type))
}

/// Checks pairwise disjointness of OR period arms (`periods.c`).
pub fn spans_pairwise_disjoint(spans: &[TimeSpan], time_type: u32) -> bool {
    for i in 0..spans.len() {
        for j in 0..i {
            if !span_before(spans[i], spans[j], time_type)
                && !span_before(spans[j], spans[i], time_type)
            {
                return false;
            }
        }
    }
    true
}

/// Tightens `span.lo` with `(val, strict)`.
pub fn tighten_lo(span: &mut TimeSpan, val: i64, strict: bool, time_type: u32) {
    if !span.lo.has {
        span.lo = TimeBound {
            has: true,
            strict,
            val,
        };
        return;
    }
    let r = cmp_time(time_type, val, span.lo.val);
    if r > 0 || (r == 0 && strict) {
        span.lo = TimeBound {
            has: true,
            strict,
            val,
        };
    }
}

/// Tightens `span.hi` with `(val, strict)`.
pub fn tighten_hi(span: &mut TimeSpan, val: i64, strict: bool, time_type: u32) {
    if !span.hi.has {
        span.hi = TimeBound {
            has: true,
            strict,
            val,
        };
        return;
    }
    let r = cmp_time(time_type, val, span.hi.val);
    if r < 0 || (r == 0 && strict) {
        span.hi = TimeBound {
            has: true,
            strict,
            val,
        };
    }
}

/// Splits normalized span `input` across normalized multi-arm `CASE WHEN` spans
/// (first-match wins, SQL semantics), returning `(sub_span, arm_index)` where
/// `arm_index == -1` denotes the `ELSE` default branch.
pub fn refine_span_by_arms(
    input: TimeSpan,
    arms: &[(SpanNorm, TimeSpan)],
    time_type: u32,
) -> Option<Vec<(TimeSpan, i32)>> {
    if input.empty {
        return Some(vec![(input, -1)]);
    }
    let mut out = Vec::new();
    let mut rem = vec![input];
    for (idx, &(norm_rc, arm)) in arms.iter().enumerate() {
        match norm_rc {
            SpanNorm::Invalid => return None,
            SpanNorm::Empty => continue,
            SpanNorm::Ok => {}
        }
        let mut next_rem = Vec::new();
        for r in rem {
            let mut inter = r;
            if arm.lo.has && (!inter.lo.has || cmp_time(time_type, arm.lo.val, inter.lo.val) > 0) {
                inter.lo = arm.lo;
            }
            if arm.hi.has && (!inter.hi.has || cmp_time(time_type, arm.hi.val, inter.hi.val) < 0) {
                inter.hi = arm.hi;
            }
            if span_nonempty(inter, time_type) {
                out.push((inter, idx as i32));
                if arm.lo.has {
                    match step_bound(time_type, arm.lo.val, -1) {
                        None => {
                            if !r.lo.has {
                                return None;
                            }
                        }
                        Some(prev) => {
                            let mut side = r;
                            side.hi = TimeBound {
                                has: true,
                                strict: false,
                                val: prev,
                            };
                            if span_nonempty(side, time_type) {
                                next_rem.push(side);
                            }
                        }
                    }
                }
                if arm.hi.has {
                    match step_bound(time_type, arm.hi.val, 1) {
                        None => {
                            if !r.hi.has {
                                return None;
                            }
                        }
                        Some(next) => {
                            let mut side = r;
                            side.lo = TimeBound {
                                has: true,
                                strict: false,
                                val: next,
                            };
                            if span_nonempty(side, time_type) {
                                next_rem.push(side);
                            }
                        }
                    }
                }
            } else {
                next_rem.push(r);
            }
        }
        rem = next_rem;
    }
    for r in rem {
        out.push((r, -1));
    }
    Some(out)
}

/// Matches `sift_agg_scope_period_label_type_ok`.
pub const fn period_label_type_ok(typid: u32, coll_valid_and_det: bool) -> bool {
    if typid == OID_INT2
        || typid == OID_INT4
        || typid == OID_INT8
        || typid == OID_BOOL
        || typid == OID_DATE
        || typid == OID_TIMESTAMP
        || typid == OID_TIMESTAMPTZ
        || typid == OID_JSONB
    {
        return true;
    }
    (typid == OID_TEXT || typid == OID_VARCHAR) && coll_valid_and_det
}

/// Matches `guc_independent_jsonb_arg_type` given `sift_agg_guc_independent_io_type(t)`.
pub const fn guc_indep_io_or_uuid(base_ok: bool, t: u32) -> bool {
    base_ok || t == OID_UUID
}

/// Matches `guc_independent_jsonb_arg_type` in `periods_case.c`.
pub const fn guc_indep_jsonb_arg(base_ok: bool, t: u32) -> bool {
    guc_indep_io_or_uuid(base_ok, t) || t == OID_JSONB || t == OID_JSON || t == OID_UNKNOWN
}

/// Matches the strict date literal pre-check in `cast_text_to_date` (`periods_case.c`).
pub fn text_is_safe_date_literal(raw: &[u8]) -> bool {
    let mut start = 0usize;
    let mut end = raw.len();
    while start < end && raw[start].is_ascii_whitespace() {
        start += 1;
    }
    while end > start && raw[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    let s = &raw[start..end];
    if s.len() == 10
        && s[0].is_ascii_digit()
        && s[1].is_ascii_digit()
        && s[2].is_ascii_digit()
        && s[3].is_ascii_digit()
        && s[4] == b'-'
        && s[5].is_ascii_digit()
        && s[6].is_ascii_digit()
        && s[7] == b'-'
        && s[8].is_ascii_digit()
        && s[9].is_ascii_digit()
    {
        return true;
    }
    s.eq_ignore_ascii_case(b"infinity")
        || s.eq_ignore_ascii_case(b"+infinity")
        || s.eq_ignore_ascii_case(b"-infinity")
        || s.eq_ignore_ascii_case(b"epoch")
}

/// Negates an interval safely without signed overflow (`periods.c` / `periods_case.c`).
pub const fn negate_interval_checked(month: i32, day: i32, time: i64) -> Option<(i32, i32, i64)> {
    if month == i32::MIN || day == i32::MIN || time == i64::MIN {
        return None;
    }
    Some((-month, -day, -time))
}

/// Converts a finite `DateADT` (`i32`) to microseconds since PG epoch (`periods_case.c`).
pub const fn date_to_ts_checked(d: i32) -> Option<i64> {
    if d == PG_DATE_NOBEGIN || d == PG_DATE_NOEND {
        return None;
    }
    (d as i64).checked_mul(PG_USECS_PER_DAY)
}

/// Matches `const_hi_micros` in `src/agg/scope/cover.c`.
pub const fn const_hi_micros(
    coltype: u32,
    consttype: u32,
    isnull: bool,
    val: i64,
    strat_raw: i32,
) -> Option<i64> {
    if isnull {
        return None;
    }
    let strat = strat_raw & !BOUND_FLAG_UTC_ONLY;
    let inc = if strat == BT_LESS_EQUAL { 1i64 } else { 0i64 };
    if coltype == OID_DATE && consttype == OID_DATE {
        let d = val as i32;
        if d == PG_DATE_NOBEGIN || d == PG_DATE_NOEND {
            return None;
        }
        let Some(hi_excl) = (d as i64 + inc).checked_mul(PG_USECS_PER_DAY) else {
            return None;
        };
        return Some(hi_excl - 1);
    }
    if (coltype == OID_TIMESTAMP && consttype == OID_TIMESTAMP)
        || (coltype == OID_TIMESTAMPTZ && consttype == OID_TIMESTAMPTZ)
    {
        if val == PG_TS_NOBEGIN || val == PG_TS_NOEND {
            return None;
        }
        return Some((val + inc) - 1);
    }
    None
}
