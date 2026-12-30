//! Pure-Rust algorithmic primitives for AGG2 execution:
//! unnest float-to-int conversion, lateral `generate_series` stepping,
//! ASOF merge/binary-search matching, and star-join range coalescing.

use core::cmp::Ordering;

/// Returns `(min, max)` inclusive bounds for `generate_series` (`INT4` vs `INT8`).
#[inline]
pub const fn series_bounds(is_int4: bool) -> (i64, i64) {
    if is_int4 {
        (i32::MIN as i64, i32::MAX as i64)
    } else {
        (i64::MIN, i64::MAX)
    }
}

/// Checks whether `value` is still within `hi` along the direction of `step`.
#[inline]
pub(crate) const fn series_within(step: i64, value: i64, hi: i64) -> bool {
    if step > 0 { value <= hi } else { value >= hi }
}

/// Advances `cur` by `step`, returning `None` if it overflows or leaves `[min, max]`.
#[inline]
pub const fn series_advance(step: i64, min: i64, max: i64, cur: i64) -> Option<i64> {
    match cur.checked_add(step) {
        Some(next) if next >= min && next <= max => Some(next),
        _ => None,
    }
}

/// Converts a JSONB float8 leaf value to a signed `bits`-wide integer (`16`, `32`, or `64`),
/// returning `None` for NaN/Inf, magnitudes >= 2^52, exact half-way ties, or out-of-range values
/// (which must fall back to the exact JSONB document cast).
#[inline]
pub fn unnest_float_to_int(bits: i32, f: f64) -> Option<i64> {
    if bits <= 0 {
        return None;
    }
    let r = f.round();
    let lim = if bits <= 64 {
        (1u64 << (bits - 1)) as f64
    } else {
        2.0_f64.powi(bits - 1)
    };
    if !f.is_finite()
        || f.abs() >= 4_503_599_627_370_496.0
        || (f - r).abs() == 0.5
        || r < -lim
        || r >= lim
    {
        return None;
    }
    Some(r as i64)
}

/// Lexicographic comparison of `(key, ts)` pairs for ASOF join streams and arrays.
#[inline]
pub(crate) fn asof_cmp2(k1: i64, t1: i64, k2: i64, t2: i64) -> Ordering {
    k1.cmp(&k2).then_with(|| t1.cmp(&t2))
}

/// Checks whether `dim_ts` satisfies the ASOF inequality against `fact_ts`.
#[inline]
pub(crate) const fn asof_qualifies(
    backward: bool,
    strict: bool,
    dim_ts: i64,
    fact_ts: i64,
) -> bool {
    if backward {
        if strict {
            dim_ts < fact_ts
        } else {
            dim_ts <= fact_ts
        }
    } else if strict {
        dim_ts > fact_ts
    } else {
        dim_ts >= fact_ts
    }
}

/// Binary-search lower bound over sorted `(key, ts)` parallel slices.
///
/// When `inclusive_above` is true, finds the first index where `(key[i], ts[i]) >= (k, t)`;
/// otherwise finds the first index where `(key[i], ts[i]) > (k, t)`.
#[inline]
pub fn asof_lower_bound(keys: &[i64], ts: &[i64], k: i64, t: i64, inclusive_above: bool) -> usize {
    sift_host::sort::partition_point_usize(0, keys.len().min(ts.len()), |mid| {
        let cmp = asof_cmp2(keys[mid], ts[mid], k, t);
        if inclusive_above {
            cmp == Ordering::Less
        } else {
            cmp != Ordering::Greater
        }
    })
}

/// Closed inclusive bounds `[lo, hi]` for a period dimension row after stepping open bounds inward.
#[inline]
pub const fn star_closed_period_range(
    mut lo: i64,
    mut hi: i64,
    lo_inc: bool,
    hi_inc: bool,
) -> Option<(i64, i64)> {
    if !lo_inc {
        if lo == i64::MAX {
            return None;
        }
        lo += 1;
    }
    if !hi_inc {
        if hi == i64::MIN {
            return None;
        }
        hi -= 1;
    }
    if lo <= hi { Some((lo, hi)) } else { None }
}

/// Coalesces the smallest gaps among sorted disjoint inclusive ranges down to at most `max_ranges`.
/// Returns the resulting number of ranges written in place at the prefix of `ranges`.
pub fn star_coalesce_ranges(ranges: &mut [(i64, i64)], max_ranges: usize) -> usize {
    let nr = ranges.len();
    if nr <= max_ranges || max_ranges < 1 {
        return nr;
    }
    if max_ranges == 1 {
        ranges[0].1 = ranges[nr - 1].1;
        return 1;
    }
    let ngaps = nr - 1;
    let mut gaps: Vec<(u64, usize)> = (0..ngaps)
        .map(|i| {
            let gap = (ranges[i + 1].0 as u64).wrapping_sub(ranges[i].1 as u64);
            (gap, i)
        })
        .collect();
    sift_host::sort::sort_unstable_by(&mut gaps[..], &mut |a, b| {
        b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1))
    });
    let mut keep = vec![false; ngaps];
    for &(_, idx) in gaps.iter().take(max_ranges - 1) {
        keep[idx] = true;
    }
    let mut out = 0usize;
    for i in 0..ngaps {
        if keep[i] {
            out += 1;
            ranges[out] = ranges[i + 1];
        } else if ranges[i + 1].1 > ranges[out].1 {
            ranges[out].1 = ranges[i + 1].1;
        }
    }
    out + 1
}

pub fn star_period_ranges(
    lower: &[i64],
    upper: &[i64],
    lo_inc: bool,
    hi_inc: bool,
    max_ranges: usize,
) -> Vec<(i64, i64)> {
    let mut ranges: Vec<(i64, i64)> = Vec::new();
    for (&lo, &hi) in lower.iter().zip(upper) {
        let Some((lo, hi)) = star_closed_period_range(lo, hi, lo_inc, hi_inc) else {
            continue;
        };
        if let Some(last) = ranges.last_mut()
            && lo <= last.1.saturating_add(1)
        {
            last.1 = last.1.max(hi);
        } else {
            ranges.push((lo, hi));
        }
    }
    let n = star_coalesce_ranges(&mut ranges, max_ranges);
    ranges.truncate(n);
    ranges
}
