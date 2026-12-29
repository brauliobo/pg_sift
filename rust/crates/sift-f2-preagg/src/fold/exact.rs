#![forbid(unsafe_code)]

//! Exactness validation, NaN/per-fact measure math, and borrowed column views
//! for safe preaggregate granule folding.

use crate::spec::{cube_dims_subset, date_month, trunc_stride, trunc_value};
use crate::wire::{
    DimKind, PreaggCubeDesc, PreaggMeasure, PreaggSketchSpec, SIFT_PCUBE_ELEM_ENUM,
    SIFT_PCUBE_KIND, SIFT_PCUBE_LIST, SIFT_PCUBE_PER_FACT, SIFT_PM_HAS_NAN, SIFT_PM_HAS_NINF,
    SIFT_PM_HAS_PINF, SIFT_PM_IS_FLOAT, SIFT_PM_SUM_NEG_ZERO, SIFT_PM_SUM_OVERFLOW,
    SIFT_PREAGG_MAX_MEAS,
};
pub use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
pub use sift_abi::col::SIFT_COLTAG_JNULL;

pub(crate) const SIFT_PAG_MONTH_DAY_MIN: i64 = -2_451_000;
pub(crate) const SIFT_PAG_MONTH_DAY_MAX: i64 = 106_751_000;
pub(crate) const SIFT_PAG_AGG_CAP: u64 = 64u64 << 20;
pub(crate) const SIFT_PAG_ROLLUP_MIN_FOLD: u64 = 2;

pub(crate) const SIFT_PSK_HLL32: u16 = 1;
pub(crate) const SIFT_PSK_HLL64: u16 = 2;
pub const SIFT_PSK_HLL_BYTES: u16 = 3;
const SIFT_PSK_KLL_DATE: u16 = 5;
const SIFT_PSK_KLL_TIMESTAMP: u16 = 6;

/// Borrowed dictionary view for one leaf column.
#[derive(Copy, Clone, Debug)]
pub enum FoldDict<'a> {
    /// Full materialized entry table (needed for `SIFT_PCUBE_ELEM_ENUM` and `SIFT_PSK_HLL_BYTES`).
    Entries(&'a [&'a [u8]]),
    /// Length-only view (zero allocation; sufficient for distincts and non-byte-sketch columns).
    LenOnly(u32),
}

impl<'a> FoldDict<'a> {
    #[inline]
    pub const fn from_entries(entries: &'a [&'a [u8]]) -> Self {
        Self::Entries(entries)
    }

    #[inline]
    pub const fn len_only(n: u32) -> Self {
        Self::LenOnly(n)
    }

    #[inline]
    pub fn len(&self) -> u32 {
        match *self {
            Self::Entries(e) => e.len() as u32,
            Self::LenOnly(n) => n,
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn get(&self, code: usize) -> Option<&'a [u8]> {
        match *self {
            Self::Entries(e) => e.get(code).copied(),
            Self::LenOnly(_) => None,
        }
    }
}

/// Borrowed column vectors for one granule batch (`SiftColIn`).
#[derive(Clone, Debug)]
pub struct FoldCol<'a> {
    pub kind: u32,
    pub scale: u8,
    pub group1: u16,
    pub i: &'a [i64],
    pub f: &'a [f64],
    pub s: Option<Vec<&'a [u8]>>,
    pub isnull: Option<&'a [bool]>,
    pub tag: Option<&'a [u8]>,
    pub eoff: Option<&'a [u32]>,
    pub dcode: Option<&'a [u32]>,
}

impl<'a> FoldCol<'a> {
    #[inline]
    pub fn is_null(&self, r: usize) -> bool {
        self.isnull.is_some_and(|n| n[r])
    }

    #[inline]
    pub(crate) fn dim_value(&self, kind: DimKind, r: usize) -> Option<i64> {
        if kind == DimKind::NullFlag {
            return Some(i64::from(!self.is_null(r)));
        }
        if self.is_null(r) {
            return None;
        }
        if kind == DimKind::Month {
            return Some(i64::from(date_month(self.i[r] as i32)));
        }
        let raw = if self.kind == SIFT_CELL_STR {
            i64::from(self.dcode?[r])
        } else {
            self.i[r]
        };
        if trunc_stride(kind) != 0 {
            trunc_value(kind, raw)
        } else {
            Some(raw)
        }
    }
}

/// Minimal shape metadata retained across stream granules (matches `SiftPreaggStream.shape`).
#[derive(Copy, Clone, Debug, Default)]
pub struct ColShape {
    pub kind: u32,
    pub scale: u8,
}

/// Options controlling one cube's granule fold.
#[derive(Copy, Clone, Debug)]
pub struct FoldCubeOpts {
    pub packed_distinct: bool,
    pub extrema_counts: bool,
    pub fact_rollup: bool,
    pub keep_rollup: bool,
    pub nan_next: [u8; 4],
}

/// Bit-exact PostgreSQL NaN fold matching `sift_nan_fold` in `src/core/ffi.h`.
#[inline]
pub fn nan_fold(nan_next: [u8; 4], avg: bool, float4: bool, prev: f64, next: f64) -> f64 {
    let op = (usize::from(avg) << 1) | usize::from(float4);
    let prev_sig = usize::from((prev.to_bits() & (1u64 << 51)) == 0);
    let next_sig = usize::from((next.to_bits() & (1u64 << 51)) == 0);
    let keep_prev = prev.is_nan()
        && (!next.is_nan() || ((nan_next[op] >> ((prev_sig << 1) | next_sig)) & 1) == 0);
    let pick = if keep_prev { prev } else { next };
    f64::from_bits(pick.to_bits() | (1u64 << 51))
}

#[inline]
fn pm_nan_sum(pm: &PreaggMeasure) -> f64 {
    let s_lo = f64::from_bits(pm.words[1]);
    let s_hi = f64::from_bits(pm.words[0]);
    let pick = if s_lo.is_nan() { s_lo } else { s_hi };
    f64::from_bits(pick.to_bits() | (1u64 << 51))
}

#[inline]
fn pm_nan_avg(pm: &PreaggMeasure) -> f64 {
    let max_f = f64::from_bits(pm.words[3]);
    let pick = if max_f.is_nan() {
        max_f
    } else {
        pm_nan_sum(pm)
    };
    f64::from_bits(pick.to_bits() | (1u64 << 51))
}

/// Bit-exact `sift_preagg_add_f8` preserving `sift_nan_next` rules for float4/float8.
pub fn measure_add_f8_exact(pm: &mut PreaggMeasure, v: f64, float4: bool, nan_next: [u8; 4]) {
    if !v.is_nan() {
        pm.add_f8(v, true);
        return;
    }
    if (pm.flags & SIFT_PM_HAS_NAN) != 0 {
        pm.words[1] = nan_fold(nan_next, false, float4, pm_nan_sum(pm), v).to_bits();
        pm.words[3] = nan_fold(nan_next, true, float4, pm_nan_avg(pm), v).to_bits();
    } else {
        pm.words[1] = v.to_bits();
        pm.words[3] = v.to_bits();
    }
    pm.words[0] = v.to_bits();
    pm.flags &= !SIFT_PM_SUM_NEG_ZERO;
    pm.count_nonnull += 1;
    pm.flags |= SIFT_PM_IS_FLOAT | SIFT_PM_HAS_NAN;
    pm.scale_or_special = pm.scale_or_special.saturating_add(1);
}

/// Adds finite `v` (the `n`-th sample, 1-based) to a Neumaier sum, switching to an
/// overflow-safe running mean if `sum + v` overflows `f64`.
#[inline]
pub(crate) fn f8_running_sum_add(
    sum: &mut f64,
    comp: &mut f64,
    overflow: &mut bool,
    n: u32,
    v: f64,
) {
    if *overflow {
        *sum += v / f64::from(n) - *sum / f64::from(n);
        return;
    }
    let t = *sum + v;
    if t.is_finite() {
        let s = *sum;
        *comp += if s.abs() >= v.abs() {
            (s - t) + v
        } else {
            (v - t) + s
        };
        *sum = t;
    } else {
        let prev_n = f64::from(n - 1);
        let mean = *sum / prev_n + *comp / prev_n;
        *sum = mean + (v / f64::from(n) - mean / f64::from(n));
        *comp = 0.0;
        *overflow = true;
    }
}

/// Finalizes the mean accumulated by [`f8_running_sum_add`].
#[inline]
pub(crate) fn f8_running_mean(sum: f64, comp: f64, overflow: bool, n: u32) -> f64 {
    if overflow {
        sum
    } else {
        let nf = f64::from(n);
        sum / nf + comp / nf
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct FactSums {
    pub(crate) cnt: [u32; SIFT_PREAGG_MAX_MEAS],
    pub(crate) flags: [u32; SIFT_PREAGG_MAX_MEAS],
    pub(crate) fsum: [f64; SIFT_PREAGG_MAX_MEAS],
    pub(crate) fcomp: [f64; SIFT_PREAGG_MAX_MEAS],
    pub(crate) isum: [i128; SIFT_PREAGG_MAX_MEAS],
}

impl FactSums {
    pub(crate) fn add_f8(&mut self, m: usize, v: f64, float4: bool, nan_next: [u8; 4]) {
        self.cnt[m] += 1;
        let n = self.cnt[m];
        if v.is_nan() {
            self.fsum[m] = if (self.flags[m] & SIFT_PM_HAS_NAN) != 0 {
                nan_fold(nan_next, true, float4, self.fsum[m], v)
            } else {
                v
            };
            self.flags[m] |= SIFT_PM_HAS_NAN;
            return;
        }
        if (self.flags[m] & SIFT_PM_HAS_NAN) != 0 {
            return;
        }
        if v.is_infinite() {
            self.flags[m] |= if v > 0.0 {
                SIFT_PM_HAS_PINF
            } else {
                SIFT_PM_HAS_NINF
            };
            return;
        }
        let mut ovf = (self.flags[m] & SIFT_PM_SUM_OVERFLOW) != 0;
        f8_running_sum_add(&mut self.fsum[m], &mut self.fcomp[m], &mut ovf, n, v);
        if ovf {
            self.flags[m] |= SIFT_PM_SUM_OVERFLOW;
        }
    }

    pub(crate) fn mean(&self, m: usize, is_float: bool) -> f64 {
        if !is_float {
            return (self.isum[m] as f64) / f64::from(self.cnt[m]);
        }
        let fl = self.flags[m];
        if (fl & SIFT_PM_HAS_NAN) != 0 {
            return f64::from_bits(self.fsum[m].to_bits() | (1u64 << 51));
        }
        if (fl & SIFT_PM_HAS_PINF) != 0 && (fl & SIFT_PM_HAS_NINF) != 0 {
            return f64::NAN;
        }
        if (fl & (SIFT_PM_HAS_PINF | SIFT_PM_HAS_NINF)) != 0 {
            return if (fl & SIFT_PM_HAS_PINF) != 0 {
                f64::INFINITY
            } else {
                f64::NEG_INFINITY
            };
        }
        f8_running_mean(
            self.fsum[m],
            self.fcomp[m],
            (fl & SIFT_PM_SUM_OVERFLOW) != 0,
            self.cnt[m],
        )
    }
}

pub(crate) fn kll_scaled_value(kind: u16, scale: u8, iv: i64) -> Option<f64> {
    if (kind == SIFT_PSK_KLL_DATE && (iv as i32 == i32::MIN || iv as i32 == i32::MAX))
        || (kind == SIFT_PSK_KLL_TIMESTAMP && (iv == i64::MIN || iv == i64::MAX))
    {
        return None;
    }
    let mut div = 1.0f64;
    for _ in 0..scale {
        div *= 10.0;
    }
    let v = (iv as f64) / div;
    v.is_finite().then_some(v)
}

fn tags_exact(
    col: &FoldCol<'_>,
    len: Option<&FoldCol<'_>>,
    nrows: usize,
    nvals: usize,
    selected: Option<&[bool]>,
) -> bool {
    let Some(tags) = col.tag else {
        return true;
    };
    if selected.is_none() || col.group1 == 0 {
        let n = if col.group1 == 0 { nrows } else { nvals };
        for r in 0..n {
            if selected.is_none_or(|s| s[r]) && tags[r] != 0 && tags[r] != SIFT_COLTAG_JNULL {
                return false;
            }
        }
    } else if let (Some(sel), Some(lcol)) = (selected, len) {
        let Some(eoff) = lcol.eoff else {
            return false;
        };
        let base = eoff[0];
        for (r, &keep) in sel.iter().enumerate().take(nrows) {
            if !keep {
                continue;
            }
            let e0 = (eoff[r] - base) as usize;
            let e1 = (eoff[r + 1] - base) as usize;
            for &t in &tags[e0..e1] {
                if t != 0 && t != SIFT_COLTAG_JNULL {
                    return false;
                }
            }
        }
    }
    true
}

fn cols_exact(
    cd: &PreaggCubeDesc,
    cols: &[FoldCol<'_>],
    len: Option<&FoldCol<'_>>,
    nrows: usize,
    nvals: usize,
    selected: Option<&[bool]>,
) -> bool {
    let nd = usize::from(cd.ndims);
    let nm = usize::from(cd.nmeasures);
    let nst = usize::from(cd.ndistinct);
    for i in 0..(nd + nm + nst) {
        let leaf = if i < nd {
            usize::from(cd.dim_leaf[i])
        } else if i < nd + nm {
            usize::from(cd.meas_leaf[i - nd])
        } else {
            usize::from(cd.dist_leaf[i - nd - nm])
        };
        let c = &cols[leaf];
        if !tags_exact(c, len, nrows, nvals, selected) {
            return false;
        }
        if i < nd {
            let dk = cd.dim_kind_at(i).unwrap_or(DimKind::Int64);
            if dk == DimKind::Month || trunc_stride(dk) != 0 {
                if c.kind != SIFT_CELL_INT {
                    return false;
                }
                let n = if c.group1 == 0 { nrows } else { nvals };
                let keep = if c.group1 == 0 { selected } else { None };
                for r in 0..n {
                    if keep.is_some_and(|s| !s[r]) || c.is_null(r) {
                        continue;
                    }
                    let v = c.i[r];
                    if dk == DimKind::Month {
                        if !(SIFT_PAG_MONTH_DAY_MIN..=SIFT_PAG_MONTH_DAY_MAX).contains(&v) {
                            return false;
                        }
                    } else if trunc_value(dk, v).is_none() {
                        return false;
                    }
                }
            }
        }
    }
    !((cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0
        && !tags_exact(
            &cols[usize::from(cd.enum_leaf)],
            len,
            nrows,
            nvals,
            selected,
        ))
}

pub(crate) fn elem_group_leaf(cd: &PreaggCubeDesc, cols: &[FoldCol<'_>]) -> usize {
    for d in (0..usize::from(cd.ndims)).rev() {
        let leaf = usize::from(cd.dim_leaf[d]);
        if cols[leaf].group1 != 0 {
            return leaf;
        }
    }
    usize::from(cd.meas_leaf[0])
}

pub(crate) fn cube_exact(
    cd: &PreaggCubeDesc,
    cols: &[FoldCol<'_>],
    len_idx: Option<usize>,
    nrows: usize,
    nvals: usize,
    selected: Option<&[bool]>,
) -> bool {
    let len = len_idx.map(|i| &cols[i]);
    if let Some(lcol) = len
        && let Some(ltags) = lcol.tag
    {
        for (r, &t) in ltags.iter().enumerate().take(nrows) {
            if selected.is_none_or(|s| s[r]) && t != 0 {
                return false;
            }
        }
    }
    if (cd.flags & SIFT_PCUBE_LIST) != 0
        && let Some(lidx) = len_idx
    {
        let g1 = (lidx + 1) as u16;
        for c in cols {
            if c.group1 == g1 && !tags_exact(c, len, nrows, nvals, selected) {
                return false;
            }
        }
    }
    cols_exact(cd, cols, len, nrows, nvals, selected)
}

pub(crate) fn sketch_exact(
    spec: PreaggSketchSpec,
    col: &FoldCol<'_>,
    dict: Option<FoldDict<'_>>,
    n: usize,
) -> bool {
    if let Some(tags) = col.tag
        && tags
            .iter()
            .take(n)
            .any(|&t| t != 0 && t != SIFT_COLTAG_JNULL)
    {
        return false;
    }
    if spec.kind == SIFT_PSK_HLL_BYTES && col.s.is_none() {
        let (Some(d), Some(dc)) = (dict, col.dcode) else {
            return false;
        };
        let dn = d.len();
        for (r, &code) in dc.iter().enumerate().take(n) {
            if !col.is_null(r) && code >= dn {
                return false;
            }
        }
    }
    true
}

/// Returns true iff `cd` is a per-fact rollup of some finer cube in `cubes`.
pub fn is_fact_rollup(cubes: &[PreaggCubeDesc], cd: &PreaggCubeDesc) -> bool {
    if (cd.flags & SIFT_PCUBE_PER_FACT) == 0 {
        return false;
    }
    let mask = SIFT_PCUBE_KIND | SIFT_PCUBE_PER_FACT;
    cubes.iter().any(|fine| {
        (fine.flags & mask) == (cd.flags & mask)
            && fine.ndims > cd.ndims
            && cube_dims_subset(cd, fine)
    })
}
