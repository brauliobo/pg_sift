//! Safe Rust zone/vqual predicate evaluation and interval algebra (`src/col/f2/agg/preagg_pred.c`).
//!
//! Replaces `zone_all`, `vq_arm_span`, `vq_merge_spans`, `vq_compile_span_clause` intersection,
//! `sift_agg_preagg_vqual_implied`, `vq_interval_verdict`, `vq_absent_zone`,
//! `sift_agg_preagg_vqual_zone`, and `sift_agg_preagg_vqual_month` with `#![forbid(unsafe_code)]` Rust.

pub const SIFT_PREAGG_VQUAL_MAX_SPANS: usize = 32;

pub const Z_MAYBE: u32 = 0;
pub const Z_NONE: u32 = 1;
pub const Z_ALL: u32 = 2;

pub use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_IN, SIFT_COL_CMP_LE,
    SIFT_COL_CMP_LT, SIFT_COL_CMP_NE, SIFT_COL_CMP_NOTIN,
};

pub use sift_abi::format::{
    SIFT_ZONE_FLOAT, SIFT_ZONE_HAS_NAN, SIFT_ZONE_KEY_ALL_ABSENT, SIFT_ZONE_KEY_ALL_PRESENT,
    SIFT_ZONE_KEY_EXACT, SIFT_ZONE_NONE, SIFT_ZONE_PROMO, SIFT_ZONE_PROMO_EXC,
};

pub const SIFT_PAG_MONTH_DAY_MIN: i64 = -2_451_000;
pub const SIFT_PAG_MONTH_DAY_MAX: i64 = 106_751_000;

/// Evaluates whether a float zone `[fmin, fmax]` proves predicate `op` with constant `c` true
/// for every row in the granule (`preagg_pred.c:zone_all` float branch).
#[inline]
pub fn zone_all_float(op: u32, c: f64, fmin: f64, fmax: f64, flags: u32, nnull: u32) -> bool {
    const DISALLOW: u32 =
        SIFT_ZONE_NONE | SIFT_ZONE_PROMO | SIFT_ZONE_PROMO_EXC | SIFT_ZONE_HAS_NAN;
    if nnull != 0 || (flags & SIFT_ZONE_FLOAT) == 0 || (flags & DISALLOW) != 0 || c.is_nan() {
        return false;
    }
    match op {
        SIFT_COL_CMP_EQ => fmin == fmax && fmin == c,
        SIFT_COL_CMP_NE => c < fmin || c > fmax,
        SIFT_COL_CMP_LT => fmax < c,
        SIFT_COL_CMP_LE => fmax <= c,
        SIFT_COL_CMP_GT => fmin > c,
        SIFT_COL_CMP_GE => fmin >= c,
        _ => false,
    }
}

/// Evaluates whether an integer zone `[zmin, zmax]` proves predicate `op` with `vals` true
/// for every row in the granule (`preagg_pred.c:zone_all` integer branch).
pub fn zone_all_int(op: u32, vals: &[i64], zmin: i64, zmax: i64, flags: u32, nnull: u32) -> bool {
    const DISALLOW: u32 = SIFT_ZONE_NONE
        | SIFT_ZONE_PROMO
        | SIFT_ZONE_PROMO_EXC
        | SIFT_ZONE_FLOAT
        | SIFT_ZONE_HAS_NAN;
    if nnull != 0 || (flags & DISALLOW) != 0 || vals.is_empty() {
        return false;
    }
    match op {
        SIFT_COL_CMP_EQ => zmin == zmax && zmin == vals[0],
        SIFT_COL_CMP_NE => vals[0] < zmin || vals[0] > zmax,
        SIFT_COL_CMP_LT => zmax < vals[0],
        SIFT_COL_CMP_LE => zmax <= vals[0],
        SIFT_COL_CMP_GT => zmin > vals[0],
        SIFT_COL_CMP_GE => zmin >= vals[0],
        SIFT_COL_CMP_IN => zmin == zmax && vals.contains(&zmin),
        SIFT_COL_CMP_NOTIN => vals.iter().all(|&v| v < zmin || v > zmax),
        _ => false,
    }
}

/// Inclusive integer interval `[lo, hi]` (`lo > hi` means empty).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct VqSpan {
    pub lo: i64,
    pub hi: i64,
}

/// Tightens `span` by one comparison `(op, k)` (`preagg_pred.c:vq_arm_span`).
/// Returns `false` if `op` is unsupported.
#[inline]
pub fn vq_span_apply_op(span: &mut VqSpan, op: u32, k: i64) -> bool {
    match op {
        SIFT_COL_CMP_GE => span.lo = span.lo.max(k),
        SIFT_COL_CMP_GT => {
            if k == i64::MAX {
                span.lo = 1;
                span.hi = 0;
            } else {
                span.lo = span.lo.max(k + 1);
            }
        }
        SIFT_COL_CMP_LE => span.hi = span.hi.min(k),
        SIFT_COL_CMP_LT => {
            if k == i64::MIN {
                span.lo = 1;
                span.hi = 0;
            } else {
                span.hi = span.hi.min(k - 1);
            }
        }
        SIFT_COL_CMP_EQ => {
            span.lo = span.lo.max(k);
            span.hi = span.hi.min(k);
        }
        _ => return false,
    }
    true
}

/// Sorts and merges overlapping or adjacent (`lo <= prev.hi + 1`) spans in place,
/// returning the merged count (`preagg_pred.c:vq_merge_spans`).
pub fn vq_merge_spans(spans: &mut [VqSpan]) -> usize {
    if spans.is_empty() {
        return 0;
    }
    sift_host::sort::sort_unstable_by_key(spans, |a| (a.lo, a.hi));
    let mut out = 0usize;
    for i in 0..spans.len() {
        let cur = spans[i];
        if out == 0 || (spans[out - 1].hi < i64::MAX && cur.lo > spans[out - 1].hi + 1) {
            spans[out] = cur;
            out += 1;
        } else if cur.hi > spans[out - 1].hi {
            spans[out - 1].hi = cur.hi;
        }
    }
    out
}

/// Intersects two sorted disjoint span arrays `a` and `b` into `out` (at most `max_spans`),
/// returning `Some(merged_len)` or `None` if intersection exceeds `max_spans`.
pub fn vq_intersect_spans(
    a_lo: &[i64],
    a_hi: &[i64],
    b: &[VqSpan],
    out_lo: &mut [i64],
    out_hi: &mut [i64],
) -> Option<usize> {
    let max_spans = out_lo.len().min(out_hi.len());
    let na = a_lo.len().min(a_hi.len());
    let mut tmp = Vec::with_capacity(max_spans);
    let (mut ia, mut ib) = (0usize, 0usize);
    while ia < na && ib < b.len() {
        let lo = a_lo[ia].max(b[ib].lo);
        let hi = a_hi[ia].min(b[ib].hi);
        if lo <= hi {
            if tmp.len() >= max_spans {
                return None;
            }
            tmp.push(VqSpan { lo, hi });
        }
        if a_hi[ia] < b[ib].hi {
            ia += 1;
        } else {
            ib += 1;
        }
    }
    let m = vq_merge_spans(&mut tmp);
    for (i, sp) in tmp.iter().take(m).enumerate() {
        out_lo[i] = sp.lo;
        out_hi[i] = sp.hi;
    }
    Some(m)
}

/// Evaluates whether every range `(rng_lo[r], rng_hi[r])` (with inclusivity flags) is covered
/// by at least one span `(vq_lo[i], vq_hi[i])` (`preagg_pred.c:sift_agg_preagg_vqual_implied`).
pub fn vq_ranges_implied(
    vq_lo: &[i64],
    vq_hi: &[i64],
    rng_lo: &[i64],
    rng_hi: &[i64],
    lo_inc: bool,
    hi_inc: bool,
) -> bool {
    let nsp = vq_lo.len().min(vq_hi.len());
    let nr = rng_lo.len().min(rng_hi.len());
    for r in 0..nr {
        let mut lo = rng_lo[r];
        let mut hi = rng_hi[r];
        if !lo_inc {
            if lo == i64::MAX {
                continue;
            }
            lo += 1;
        }
        if !hi_inc {
            if hi == i64::MIN {
                continue;
            }
            hi -= 1;
        }
        if lo > hi {
            continue;
        }
        let covered = (0..nsp).any(|i| vq_lo[i] <= lo && hi <= vq_hi[i]);
        if !covered {
            return false;
        }
    }
    true
}

/// Classifies interval `[lo, hi]` against sorted vqual spans (`preagg_pred.c:vq_interval_verdict`).
#[inline]
pub fn vq_interval_verdict(vq_lo: &[i64], vq_hi: &[i64], lo: i64, hi: i64, nonnull: bool) -> u32 {
    let mut any = false;
    for (&slo, &shi) in vq_lo.iter().zip(vq_hi.iter()) {
        if nonnull && slo <= lo && hi <= shi {
            return Z_ALL;
        }
        if hi >= slo && lo <= shi {
            any = true;
        }
    }
    if any { Z_MAYBE } else { Z_NONE }
}

/// Evaluates key-absence verdict from zone flags (`preagg_pred.c:vq_absent_zone`).
#[inline]
pub const fn vq_absent_zone_flags(has_zone: bool, flags: u32) -> u32 {
    if !has_zone || (flags & SIFT_ZONE_KEY_EXACT) == 0 {
        return Z_MAYBE;
    }
    if (flags & SIFT_ZONE_KEY_ALL_ABSENT) != 0 {
        Z_ALL
    } else if (flags & SIFT_ZONE_KEY_ALL_PRESENT) != 0 {
        Z_NONE
    } else {
        Z_MAYBE
    }
}

#[derive(Debug)]
pub struct VqEvalZoneArgs<'a0, 'a1> {
    pub always_true: bool,
    pub key_absent: bool,
    pub vq_lo: &'a0 [i64],
    pub vq_hi: &'a1 [i64],
    pub has_zone: bool,
    pub exc: bool,
    pub z_flags: u32,
    pub z_min: i64,
    pub z_max: i64,
    pub z_nnull: u32,
    pub has_int_range: bool,
}
/// Evaluates a compiled vqual against a granule zone (`preagg_pred.c:sift_agg_preagg_vqual_zone`).
#[inline]
pub fn vq_eval_zone(
    VqEvalZoneArgs {
        always_true,
        key_absent,
        vq_lo,
        vq_hi,
        has_zone,
        exc,
        z_flags,
        z_min,
        z_max,
        z_nnull,
        has_int_range,
    }: VqEvalZoneArgs<'_, '_>,
) -> u32 {
    const DISALLOW: u32 =
        SIFT_ZONE_PROMO | SIFT_ZONE_PROMO_EXC | SIFT_ZONE_FLOAT | SIFT_ZONE_HAS_NAN;
    if always_true {
        return Z_ALL;
    }
    if !has_zone || exc {
        return Z_MAYBE;
    }
    if key_absent {
        return vq_absent_zone_flags(true, z_flags);
    }
    if (z_flags & SIFT_ZONE_NONE) != 0 {
        return Z_NONE;
    }
    if !has_int_range || (z_flags & DISALLOW) != 0 {
        return Z_MAYBE;
    }
    vq_interval_verdict(vq_lo, vq_hi, z_min, z_max, z_nnull == 0)
}
