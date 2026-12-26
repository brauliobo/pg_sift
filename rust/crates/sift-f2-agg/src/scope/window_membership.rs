//! Extended pure safe Rust scope execution kernels for
//! `scope/{merge,run_member,run_time,run_ext,run_map_each,dim_ext,topn_fetch}.c`.

use sift_f2_cube::shape::{
    SIFT_SCOPE_DIMS_CAP, SIFT_SCOPE_NO_MONTH, SIFT_SCOPE_RDIMS_CAP, f8_cmp, scope_day_end,
    scope_day_of, scope_day_start, scope_month_end, scope_month_first, scope_month_of,
    scope_month_start,
};

use crate::scope::exec::{GRAIN_MONTH, GRAIN_QUARTER, GRAIN_YEAR};
use crate::two_scope::{ScopeMonthWindowC, scope_ends_by};

/// C-ABI mirror of `SiftScopeSpan` (`src/col/f2/cube/meta.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeSpanC {
    pub all: bool,
    pub hi_open: bool,
    pub lo: i64,
    pub hi: i64,
}

impl ScopeSpanC {
    pub const ALL: Self = Self {
        all: true,
        hi_open: false,
        lo: 0,
        hi: 0,
    };

    #[inline]
    pub const fn is_empty(self) -> bool {
        !self.all && !self.hi_open && self.lo >= self.hi
    }

    #[inline]
    pub const fn union(self, other: Self) -> Self {
        if self.all || other.all {
            return Self::ALL;
        }
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        Self {
            all: false,
            hi_open: self.hi_open || other.hi_open,
            lo: if self.lo < other.lo {
                self.lo
            } else {
                other.lo
            },
            hi: if self.hi > other.hi {
                self.hi
            } else {
                other.hi
            },
        }
    }
}

/// Converts a [`ScopeMonthWindowC`] into its covering [`ScopeSpanC`] (`sift_f2_scope_window_span`).
#[inline]
pub const fn window_to_span(w: &ScopeMonthWindowC) -> ScopeSpanC {
    if !w.ranged {
        return ScopeSpanC::ALL;
    }
    if w.empty {
        return ScopeSpanC {
            all: false,
            hi_open: false,
            lo: 0,
            hi: 0,
        };
    }
    ScopeSpanC {
        all: !w.has_lo && w.hi_max,
        hi_open: w.hi_max,
        lo: if w.has_lo {
            scope_month_first(w.first)
        } else {
            i64::MIN
        },
        hi: if w.hi_max {
            i64::MAX
        } else {
            scope_month_end(w.last)
        },
    }
}

/// Unions `wins[0..]` into a single [`ScopeSpanC`] (`sift_f2_scope_union_window_spans`).
pub fn union_window_spans(wins: &[ScopeMonthWindowC]) -> ScopeSpanC {
    let mut span = ScopeSpanC::default();
    for (i, w) in wins.iter().enumerate() {
        let s = window_to_span(w);
        span = if i == 0 { s } else { span.union(s) };
    }
    span
}

/// Returns inclusive `(lo_month, hi_month)` for `grain` + `bucket` (`sift_f2_scope_bucket_months`).
#[inline]
pub const fn bucket_months_range(grain: u32, bucket: i32) -> Option<(i32, i32)> {
    match grain {
        GRAIN_MONTH => Some((bucket, bucket)),
        GRAIN_QUARTER => {
            let lo = bucket.wrapping_mul(3);
            Some((lo, lo.wrapping_add(2)))
        }
        GRAIN_YEAR => {
            let lo = bucket.wrapping_sub(2000).wrapping_mul(12);
            Some((lo, lo.wrapping_add(11)))
        }
        _ => None,
    }
}

/// True when `w` is unranged or aligns to whole calendar months.
#[inline]
pub const fn whole_month_range(w: &ScopeMonthWindowC) -> bool {
    if !w.ranged {
        return true;
    }
    if w.has_lo && w.lo != scope_month_first(w.first) {
        return false;
    }
    if !w.hi_max && !scope_ends_by(scope_month_end(w.last), w.hi) {
        return false;
    }
    true
}

/// True when `month` is completely contained inside `w`.
#[inline]
pub const fn month_is_whole(w: &ScopeMonthWindowC, month: i32) -> bool {
    w.lo <= scope_month_first(month) && (w.hi_max || scope_ends_by(scope_month_end(month), w.hi))
}

/// True when `mo` falls inside `w`'s inclusive month range.
#[inline]
pub const fn window_has_month(w: &ScopeMonthWindowC, mo: i32) -> bool {
    !w.ranged || ((!w.has_lo || mo >= w.first) && (w.hi_max || mo <= w.last))
}

/// Split of a distinct-count window into whole months + at most 2 partial edge spans (`DistWindowParts`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct DistWindowPartsC {
    pub has_whole: bool,
    pub whole_lo: i32,
    pub whole_hi: i32,
    pub nedges: i32,
    pub edges: [ScopeSpanC; 2],
}

impl DistWindowPartsC {
    fn add_edge(&mut self, lo: i64, hi: i64) {
        if (self.nedges as usize) < 2 {
            self.edges[self.nedges as usize] = ScopeSpanC {
                all: false,
                hi_open: false,
                lo,
                hi,
            };
            self.nedges += 1;
        }
    }
}

/// Splits a scope window/bucket into whole months + partial edges (`dist_window_split` in `run_member.c`).
pub fn dist_window_split(
    by_month: bool,
    w: Option<&ScopeMonthWindowC>,
    grain: u32,
    month: i32,
) -> Option<DistWindowPartsC> {
    let mut out = DistWindowPartsC::default();
    if by_month {
        let (b_lo_mo, b_hi_mo) = bucket_months_range(grain, month)?;
        let Some(w) = w.filter(|w| w.ranged) else {
            out.has_whole = true;
            out.whole_lo = b_lo_mo;
            out.whole_hi = b_hi_mo;
            return Some(out);
        };
        if w.empty {
            return Some(out);
        }
        let b_lo = scope_month_first(b_lo_mo);
        let b_hi = scope_month_end(b_hi_mo);
        let eff_lo = if w.has_lo { w.lo.max(b_lo) } else { b_lo };
        let eff_hi_max = w.hi_max && b_hi == i64::MAX;
        let eff_hi = if w.hi_max { b_hi } else { w.hi.min(b_hi) };
        if !eff_hi_max && eff_lo >= eff_hi {
            return Some(out);
        }
        let m0 = scope_month_of(eff_lo);
        let m0_end = scope_month_end(m0);
        if eff_lo > scope_month_first(m0) {
            if eff_hi_max && m0_end == i64::MAX {
                return None;
            }
            out.add_edge(
                eff_lo,
                if eff_hi_max {
                    m0_end
                } else {
                    eff_hi.min(m0_end)
                },
            );
            out.whole_lo = m0 + 1;
        } else {
            out.whole_lo = m0;
        }
        if eff_hi_max {
            out.whole_hi = b_hi_mo;
        } else {
            let m1 = scope_month_of(eff_hi - 1);
            if !scope_ends_by(scope_month_end(m1), eff_hi) {
                if m1 >= out.whole_lo {
                    out.add_edge(scope_month_first(m1), eff_hi);
                }
                out.whole_hi = m1 - 1;
            } else {
                out.whole_hi = m1;
            }
        }
    } else {
        let Some(w) = w.filter(|w| w.ranged) else {
            out.has_whole = true;
            out.whole_lo = SIFT_SCOPE_NO_MONTH;
            out.whole_hi = SIFT_SCOPE_NO_MONTH;
            return Some(out);
        };
        if w.empty {
            return Some(out);
        }
        if w.has_lo && w.lo > scope_month_first(w.first) {
            let m0_end = scope_month_end(w.first);
            if w.hi_max && m0_end == i64::MAX {
                return None;
            }
            out.add_edge(w.lo, if w.hi_max { m0_end } else { w.hi.min(m0_end) });
            out.whole_lo = w.first + 1;
        } else {
            out.whole_lo = if w.has_lo {
                w.first
            } else {
                SIFT_SCOPE_NO_MONTH + 1
            };
        }
        if !w.hi_max && !scope_ends_by(scope_month_end(w.last), w.hi) {
            if !w.has_lo || w.last >= out.whole_lo {
                out.add_edge(scope_month_first(w.last), w.hi);
            }
            out.whole_hi = w.last - 1;
        } else {
            out.whole_hi = if w.hi_max { i32::MAX } else { w.last };
        }
    }
    out.has_whole = out.whole_lo <= out.whole_hi;
    if out.nedges == 2 && out.edges[0].hi == out.edges[1].lo {
        out.edges[0].hi = out.edges[1].hi;
        out.nedges = 1;
    }
    Some(out)
}

/// Computes whole-month bounds `(mo_lo, mo_hi)` for map/dim entity-month distinct (`map_dim_dist_months`).
pub fn map_dim_dist_months(
    by_month: bool,
    w: Option<&ScopeMonthWindowC>,
    grain: u32,
    bucket: i32,
) -> Option<(i32, i32)> {
    if by_month {
        let (mut lo, mut hi) = bucket_months_range(grain, bucket)?;
        let Some(w) = w.filter(|w| w.ranged) else {
            return Some((lo, hi));
        };
        if !whole_month_range(w) {
            return None;
        }
        if w.has_lo && w.first > lo {
            lo = w.first;
        }
        if !w.hi_max && w.last < hi {
            hi = w.last;
        }
        return (lo <= hi).then_some((lo, hi));
    }
    let Some(w) = w.filter(|w| w.ranged) else {
        return Some((SIFT_SCOPE_NO_MONTH, SIFT_SCOPE_NO_MONTH));
    };
    if !whole_month_range(w) {
        return None;
    }
    let lo = if w.has_lo {
        w.first
    } else {
        SIFT_SCOPE_NO_MONTH + 1
    };
    let hi = if w.hi_max { i32::MAX } else { w.last };
    Some((lo, hi))
}

/// Computes day-aligned bounds `(day_lo, day_hi)` for map/dim entity-month day-mask distinct (`map_dim_dist_days`).
pub fn map_dim_dist_days(
    by_month: bool,
    w: Option<&ScopeMonthWindowC>,
    grain: u32,
    bucket: i32,
) -> Option<(i32, i32)> {
    let mut c_lo = i64::MIN;
    let mut c_hi = i64::MAX;
    let mut has_lo = false;
    let mut has_hi = false;
    if by_month {
        let (m_lo, m_hi) = bucket_months_range(grain, bucket)?;
        c_lo = scope_month_start(m_lo);
        c_hi = scope_month_end(m_hi);
        has_lo = true;
        has_hi = true;
    }
    if let Some(w) = w.filter(|w| w.ranged) {
        if w.has_lo && (!has_lo || w.lo > c_lo) {
            c_lo = w.lo;
            has_lo = true;
        }
        if !w.hi_max && (!has_hi || w.hi < c_hi) {
            c_hi = w.hi;
            has_hi = true;
        }
    }
    const SAFE_MIN: i64 = -200_000_000_000_000_000;
    const SAFE_MAX: i64 = 9_000_000_000_000_000_000;
    if !has_lo || !has_hi || c_lo >= c_hi || c_lo < SAFE_MIN || c_hi > SAFE_MAX {
        return None;
    }
    let d_lo = scope_day_of(c_lo);
    let d_hi = scope_day_of(c_hi - 1);
    if c_lo != scope_day_start(d_lo) || c_hi != scope_day_end(d_hi) || d_lo > d_hi {
        return None;
    }
    Some((d_lo, d_hi))
}

/// Merges `(smin, smax)` into `(minp, maxp)` using integer or PostgreSQL float8 order (`sift_f2_scope_merge_minmax`).
#[inline]
pub fn merge_minmax(
    minp: &mut i64,
    maxp: &mut i64,
    smin: i64,
    smax: i64,
    is_float: bool,
    first: bool,
) {
    if first {
        *minp = smin;
        *maxp = smax;
    } else if is_float {
        if f8_cmp(f64::from_bits(smin as u64), f64::from_bits(*minp as u64)).is_lt() {
            *minp = smin;
        }
        if f8_cmp(f64::from_bits(smax as u64), f64::from_bits(*maxp as u64)).is_gt() {
            *maxp = smax;
        }
    } else {
        if smin < *minp {
            *minp = smin;
        }
        if smax > *maxp {
            *maxp = smax;
        }
    }
}

/// Sorts and deduplicates `months` in place, returning the unique count.
pub fn sort_dedup_i32(vals: &mut [i32]) -> usize {
    super::exec::sort_dedup_slice(vals)
}

/// Checks if `pk` converts safely from `from_bits` (`2`, `4`, or `8` bytes) to `to_bits` (`2`, `4`, `8`).
#[inline]
pub const fn check_int_fk_range(v: i64, to_bytes: u8) -> bool {
    match to_bytes {
        2 => v >= i16::MIN as i64 && v <= i16::MAX as i64,
        4 => v >= i32::MIN as i64 && v <= i32::MAX as i64,
        8 => true,
        _ => false,
    }
}

/// Result of selecting a dimension or rollup table from a cube shape.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct DimSelection {
    pub is_rollup: bool,
    pub idx: usize,
    pub nk: u32,
    pub rdims: [u8; SIFT_SCOPE_RDIMS_CAP],
    pub dim_slot: [i32; SIFT_SCOPE_DIMS_CAP],
}

/// Selects the narrowest non-overflowing dim or rollup covering `dim_mask` (`sift_f2_scope_select_dim`).
#[allow(clippy::too_many_arguments)]
pub fn select_dim_level(
    use_rollup: i32,
    dim_mask: u32,
    ndims: u16,
    nrollups: u8,
    rollup_nds: &[u8],
    rollup_dims: &[[u8; SIFT_SCOPE_RDIMS_CAP]],
    rollup_overflow: &[bool],
    dim_overflow: &[bool],
) -> Option<DimSelection> {
    let mut rdims = [0u8; SIFT_SCOPE_RDIMS_CAP];
    let mut dim_slot = [-1i32; SIFT_SCOPE_DIMS_CAP];
    let (is_rollup, idx, nk) = if use_rollup >= 0 {
        let r = use_rollup as usize;
        if r >= usize::from(nrollups) || rollup_overflow[r] {
            return None;
        }
        let nd = usize::from(rollup_nds[r]);
        rdims[..nd].copy_from_slice(&rollup_dims[r][..nd]);
        (true, r, nd as u32)
    } else if dim_mask.count_ones() == 1 {
        let d = dim_mask.trailing_zeros() as usize;
        if d >= usize::from(ndims) || dim_overflow[d] {
            return None;
        }
        rdims[0] = d as u8;
        (false, d, 1)
    } else {
        let mut best: Option<(usize, u8)> = None;
        for r in 0..usize::from(nrollups) {
            if rollup_overflow[r] {
                continue;
            }
            let nd = rollup_nds[r];
            let mut rm = 0u32;
            for &d in &rollup_dims[r][..usize::from(nd)] {
                rm |= 1u32 << d;
            }
            if (dim_mask & !rm) == 0 && best.is_none_or(|(_, bnd)| nd < bnd) {
                best = Some((r, nd));
            }
        }
        let (r, nd) = best?;
        let nd_u = usize::from(nd);
        rdims[..nd_u].copy_from_slice(&rollup_dims[r][..nd_u]);
        (true, r, u32::from(nd))
    };
    for (i, &d) in rdims.iter().enumerate().take(nk as usize) {
        if usize::from(d) < SIFT_SCOPE_DIMS_CAP {
            dim_slot[usize::from(d)] = i as i32;
        }
    }
    Some(DimSelection {
        is_rollup,
        idx,
        nk,
        rdims,
        dim_slot,
    })
}
