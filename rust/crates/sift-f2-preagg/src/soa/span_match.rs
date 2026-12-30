//! Compact O(1) / O(log M) span matcher for PAG2 SoA block pruning and
//! predicate-first per-cell dimension filtering.

use crate::soa::prune::DimBound;
use crate::wire::lead_bloom_bits;

const FIB_MUL: u64 = 0x9E37_79B9_7F4A_7C15;
const SENTINEL_STEP: u64 = 0x517C_C1B7_2722_0A95;
const POINT_HASH_MIN_LEN: usize = 5;
const MAX_CACHED_SPANS: usize = 4096;

#[inline(always)]
pub(crate) const fn ord_key(key: i64, uns: bool) -> i64 {
    if uns {
        ((key as u64) ^ (1u64 << 63)) as i64
    } else {
        key
    }
}

#[inline(always)]
const fn unord_key(ord: i64, uns: bool) -> i64 {
    ord_key(ord, uns)
}

#[inline(always)]
const fn ord_span_to_uw(lo_ord: i64, hi_ord: i64, uns: bool) -> (u64, u64) {
    let lo_u = unord_key(lo_ord, uns) as u64;
    let hi_u = unord_key(hi_ord, uns) as u64;
    (lo_u, hi_u.wrapping_sub(lo_u))
}

#[inline(always)]
pub(crate) fn point_hash_contains(
    slots: &[u64],
    shift: u32,
    mask: usize,
    sentinel: u64,
    key: u64,
) -> bool {
    if key == sentinel {
        return false;
    }
    let mut idx = ((key.wrapping_mul(FIB_MUL) >> shift) as usize) & mask;
    loop {
        let slot = slots[idx];
        if slot == key {
            return true;
        }
        if slot == sentinel {
            return false;
        }
        idx = (idx + 1) & mask;
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) enum SpanMatcher {
    #[default]
    All,
    Empty,
    Range {
        lo_u: u64,
        span: u64,
        lo_ord: i64,
        hi_ord: i64,
        uns: bool,
    },
    TwoSpans {
        lo0: u64,
        w0: u64,
        lo1: u64,
        w1: u64,
        s0: (i64, i64),
        s1: (i64, i64),
        uns: bool,
    },
    PointHash {
        slots: Vec<u64>,
        shift: u32,
        mask: usize,
        sentinel: u64,
        sorted_ord: Vec<i64>,
        uns: bool,
    },
    SortedSpans {
        spans_ord: Vec<(i64, i64)>,
        spans_uw: Vec<(u64, u64)>,
        uns: bool,
    },
}

impl SpanMatcher {
    pub(crate) fn from_bound(b: &DimBound, uns: bool) -> Self {
        Self::from_bound_inner(b, uns, true)
    }

    pub(crate) fn from_bound_for_blocks(b: &DimBound, uns: bool) -> Self {
        Self::from_bound_inner(b, uns, false)
    }

    fn from_bound_inner(b: &DimBound, uns: bool, build_hash: bool) -> Self {
        let bound_lo = if b.has_lo {
            ord_key(b.lo, uns)
        } else {
            i64::MIN
        };
        let bound_hi = if b.has_hi {
            ord_key(b.hi, uns)
        } else {
            i64::MAX
        };
        if bound_lo > bound_hi {
            return Self::Empty;
        }
        if b.spans.is_empty() {
            if !b.has_lo && !b.has_hi {
                return Self::All;
            }
            let (lo_u, span) = ord_span_to_uw(bound_lo, bound_hi, uns);
            return Self::Range {
                lo_u,
                span,
                lo_ord: bound_lo,
                hi_ord: bound_hi,
                uns,
            };
        }

        let mut norm: Vec<(i64, i64)> = Vec::with_capacity(b.spans.len());
        let mut sorted_disjoint = true;
        let mut prev_hi = i64::MIN;
        for &(slo, shi) in &b.spans {
            let a = ord_key(slo, uns).max(bound_lo);
            let c = ord_key(shi, uns).min(bound_hi);
            if a <= c {
                if !norm.is_empty() && a <= prev_hi {
                    sorted_disjoint = false;
                }
                prev_hi = c;
                norm.push((a, c));
            }
        }
        if norm.is_empty() {
            return Self::Empty;
        }
        if !sorted_disjoint {
            norm.sort_unstable();

            // Merge strictly overlapping spans only (not adjacent points),
            // preserving exact per-point lead-key Bloom pruning semantics.
            let mut w = 0usize;
            for i in 1..norm.len() {
                let (a, c) = norm[i];
                if a <= norm[w].1 {
                    if c > norm[w].1 {
                        norm[w].1 = c;
                    }
                } else {
                    w += 1;
                    norm[w] = (a, c);
                }
            }
            norm.truncate(w + 1);
        }

        match norm.as_slice() {
            [(lo_ord, hi_ord)] => {
                let (lo_u, span) = ord_span_to_uw(*lo_ord, *hi_ord, uns);
                Self::Range {
                    lo_u,
                    span,
                    lo_ord: *lo_ord,
                    hi_ord: *hi_ord,
                    uns,
                }
            }
            [s0, s1] => {
                let (lo0, w0) = ord_span_to_uw(s0.0, s0.1, uns);
                let (lo1, w1) = ord_span_to_uw(s1.0, s1.1, uns);
                Self::TwoSpans {
                    lo0,
                    w0,
                    lo1,
                    w1,
                    s0: *s0,
                    s1: *s1,
                    uns,
                }
            }
            _ if build_hash
                && norm.len() >= POINT_HASH_MIN_LEN
                && norm.iter().all(|&(a, c)| a == c) =>
            {
                let sorted_ord: Vec<i64> = norm.iter().map(|&(a, _)| a).collect();
                build_point_hash(sorted_ord, uns)
            }
            _ => {
                let spans_uw = if build_hash {
                    norm.iter()
                        .map(|&(a, c)| ord_span_to_uw(a, c, uns))
                        .collect()
                } else {
                    Vec::new()
                };
                Self::SortedSpans {
                    spans_ord: norm,
                    spans_uw,
                    uns,
                }
            }
        }
    }

    /// Priority key for ordering constrained dimensions in prefiltering:
    /// lower values run first (empty/point/point-set/narrow ranges before wide ranges).
    pub(crate) fn selectivity_rank(&self) -> (u8, u64) {
        match self {
            Self::Empty => (0, 0),
            Self::Range { span: 0, .. } => (1, 0),
            Self::PointHash { sorted_ord, .. } => (2, sorted_ord.len() as u64),
            Self::TwoSpans { w0, w1, .. } => (3, w0.saturating_add(*w1).saturating_add(2)),
            Self::SortedSpans { spans_uw, .. } => {
                let total = spans_uw
                    .iter()
                    .fold(0u64, |acc, &(_, w)| acc.saturating_add(w).saturating_add(1));
                (4, total)
            }
            Self::Range { span, .. } => (5, *span),
            Self::All => (6, u64::MAX),
        }
    }

    #[inline(always)]
    pub(crate) fn matches_key(&self, key: i64) -> bool {
        let ku = key as u64;
        match self {
            Self::All => true,
            Self::Empty => false,
            Self::Range { lo_u, span, .. } => ku.wrapping_sub(*lo_u) <= *span,
            Self::TwoSpans {
                lo0, w0, lo1, w1, ..
            } => ku.wrapping_sub(*lo0) <= *w0 || ku.wrapping_sub(*lo1) <= *w1,
            Self::PointHash {
                slots,
                shift,
                mask,
                sentinel,
                ..
            } => point_hash_contains(slots, *shift, *mask, *sentinel, ku),
            Self::SortedSpans {
                spans_ord,
                spans_uw,
                uns,
            } => {
                if !spans_uw.is_empty() && spans_uw.len() <= 4 {
                    for &(lo_u, w) in spans_uw {
                        if ku.wrapping_sub(lo_u) <= w {
                            return true;
                        }
                    }
                    false
                } else {
                    let k_ord = ord_key(key, *uns);
                    let idx = spans_ord.partition_point(|&(_, hi)| hi < k_ord);
                    idx < spans_ord.len() && spans_ord[idx].0 <= k_ord
                }
            }
        }
    }

    pub(crate) fn matches_block(
        &self,
        min_key: i64,
        max_key: i64,
        check_bloom: bool,
        lead_bloom: u64,
    ) -> bool {
        match self {
            Self::All => true,
            Self::Empty => false,
            Self::Range {
                lo_ord,
                hi_ord,
                uns,
                ..
            } => {
                let mn = ord_key(min_key, *uns);
                let mx = ord_key(max_key, *uns);
                if mx < *lo_ord || mn > *hi_ord {
                    return false;
                }
                if check_bloom && lo_ord == hi_ord {
                    let bits = lead_bloom_bits(unord_key(*lo_ord, *uns));
                    return (lead_bloom & bits) == bits;
                }
                true
            }
            Self::TwoSpans { s0, s1, uns, .. } => {
                let mn = ord_key(min_key, *uns);
                let mx = ord_key(max_key, *uns);
                for &(slo, shi) in [s0, s1] {
                    if mx >= slo && mn <= shi {
                        if check_bloom && slo == shi {
                            let bits = lead_bloom_bits(unord_key(slo, *uns));
                            if (lead_bloom & bits) != bits {
                                continue;
                            }
                        }
                        return true;
                    }
                }
                false
            }
            Self::PointHash {
                sorted_ord, uns, ..
            } => {
                let mn = ord_key(min_key, *uns);
                let mx = ord_key(max_key, *uns);
                let Some(&last) = sorted_ord.last() else {
                    return false;
                };
                if mx < sorted_ord[0] || mn > last {
                    return false;
                }
                let idx = sorted_ord.partition_point(|&k| k < mn);
                if !check_bloom {
                    return idx < sorted_ord.len() && sorted_ord[idx] <= mx;
                }
                for &k_ord in &sorted_ord[idx..] {
                    if k_ord > mx {
                        break;
                    }
                    let bits = lead_bloom_bits(unord_key(k_ord, *uns));
                    if (lead_bloom & bits) == bits {
                        return true;
                    }
                }
                false
            }
            Self::SortedSpans { spans_ord, uns, .. } => {
                let mn = ord_key(min_key, *uns);
                let mx = ord_key(max_key, *uns);
                let Some(&(_, last_hi)) = spans_ord.last() else {
                    return false;
                };
                if mx < spans_ord[0].0 || mn > last_hi {
                    return false;
                }
                let idx = spans_ord.partition_point(|&(_, hi)| hi < mn);
                if !check_bloom {
                    return idx < spans_ord.len() && spans_ord[idx].0 <= mx;
                }
                for &(slo, shi) in &spans_ord[idx..] {
                    if slo > mx {
                        break;
                    }
                    if slo == shi {
                        let bits = lead_bloom_bits(unord_key(slo, *uns));
                        if (lead_bloom & bits) != bits {
                            continue;
                        }
                    }
                    return true;
                }
                false
            }
        }
    }
}

fn build_point_hash(sorted_ord: Vec<i64>, uns: bool) -> SpanMatcher {
    let cap = (sorted_ord.len() * 2).next_power_of_two().max(16);
    let shift = 64 - cap.trailing_zeros();
    let mask = cap - 1;

    let mut sentinel = FIB_MUL;
    while sorted_ord
        .binary_search(&ord_key(sentinel as i64, uns))
        .is_ok()
    {
        sentinel = sentinel.wrapping_add(SENTINEL_STEP);
    }

    let mut slots = vec![sentinel; cap];
    for &k_ord in &sorted_ord {
        let key = unord_key(k_ord, uns) as u64;
        let mut idx = ((key.wrapping_mul(FIB_MUL) >> shift) as usize) & mask;
        while slots[idx] != sentinel {
            idx = (idx + 1) & mask;
        }
        slots[idx] = key;
    }

    SpanMatcher::PointHash {
        slots,
        shift,
        mask,
        sentinel,
        sorted_ord,
        uns,
    }
}

/// Reusable per-dimension compiled [`SpanMatcher`] cached across granules.
#[derive(Default)]
pub(crate) struct CachedDimMatcher {
    valid: bool,
    uns: bool,
    has_lo: bool,
    has_hi: bool,
    lo: i64,
    hi: i64,
    raw_spans: Vec<(i64, i64)>,
    matcher: SpanMatcher,
}

impl CachedDimMatcher {
    pub(crate) fn get_or_build(&mut self, b: &DimBound, uns: bool) -> &SpanMatcher {
        let same = self.valid
            && self.uns == uns
            && self.has_lo == b.has_lo
            && self.has_hi == b.has_hi
            && (!b.has_lo || self.lo == b.lo)
            && (!b.has_hi || self.hi == b.hi)
            && self.raw_spans.as_slice() == b.spans.as_slice();
        if !same {
            self.matcher = SpanMatcher::from_bound(b, uns);
            self.valid = true;
            self.uns = uns;
            self.has_lo = b.has_lo;
            self.has_hi = b.has_hi;
            self.lo = b.lo;
            self.hi = b.hi;
            self.raw_spans.clear();
            self.raw_spans.extend_from_slice(&b.spans);
        }
        &self.matcher
    }

    #[inline(always)]
    pub(crate) fn matcher(&self) -> &SpanMatcher {
        &self.matcher
    }

    pub(crate) fn trim_oversized(&mut self) {
        if self.raw_spans.capacity() > MAX_CACHED_SPANS {
            *self = Self::default();
        }
    }
}
