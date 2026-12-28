//! Pure safe Rust execution kernels for two-level scope summaries (`src/col/f2/agg/two_scope/*`).
//!
//! Covers:
//! - Inclusive day-span sorting, merging, intersection, and predicate parsing
//! - Day-span to `ScopeDayWindow` conversion & entity-month whole-month bounds
//! - Dimension filter evaluation (INT / DICT / IN-set with SQL 3-value & unseen semantics)
//! - Two-level dim-group open-addressing hash-table accumulation & entity-month distinct dedup
//! - Deterministic `fsum_of_double` 26-bit grid accumulator & outer `AggAcc` construction
//! - Shared 5-bin predicate mask computation (`compute_bin_mask`)
//! - Range-dimension overlap pair check.

pub use crate::scope::merge_lookup::{SIFT_SCOPE_DIM_DICT_NULL, SIFT_SCOPE_DIM_DICT_UNSEEN};
use std::collections::HashMap;

use sift_f2_cube::shape::{
    SIFT_SCOPE_DIMS_CAP, SIFT_SCOPE_NO_MONTH, f8_add, f8_cmp, scope_month_end, scope_month_first,
    scope_month_of,
};

pub use sift_abi::pg::USECS_PER_DAY;
pub const SIFT_SCOPE_DIM_NULL: i64 = i64::MIN;
pub const SIFT_SCOPE_LIST_ENUM_MAX: usize = 12;

/// Inclusive DateADT span (`DaySpan` in `two_scope/int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DaySpan {
    pub lo: i64,
    pub hi: i64,
}

/// Saturating `v * unit` matching `sift_scope_scale_time`.
#[inline]
pub(crate) const fn scope_scale_time(v: i64, unit: i64) -> i64 {
    if unit <= 0 {
        return 0;
    }
    if v < i64::MIN / unit {
        i64::MIN
    } else if v > i64::MAX / unit {
        i64::MAX
    } else {
        v * unit
    }
}

/// True when `end < i64::MAX && end <= hi` (`sift_scope_ends_by`).
#[inline]
pub(crate) const fn scope_ends_by(end: i64, hi: i64) -> bool {
    end < i64::MAX && end <= hi
}

/// Sorts and merges overlapping or adjacent inclusive [`DaySpan`]s in place, returning the new length.
pub fn merge_day_spans(sp: &mut [DaySpan]) -> usize {
    if sp.is_empty() {
        return 0;
    }
    sift_host::sort::sort_unstable_by(&mut sp[..], &mut |a, b| {
        a.lo.cmp(&b.lo).then_with(|| a.hi.cmp(&b.hi))
    });
    let mut out = 0usize;
    for i in 0..sp.len() {
        let cur = sp[i];
        if cur.lo > cur.hi {
            continue;
        }
        if out == 0
            || (cur.lo != i64::MIN && sp[out - 1].hi < i64::MAX && cur.lo > sp[out - 1].hi + 1)
        {
            sp[out] = cur;
            out += 1;
        } else if cur.hi > sp[out - 1].hi {
            sp[out - 1].hi = cur.hi;
        }
    }
    out
}

/// Intersects two sorted/unsorted [`DaySpan`] arrays and merges the result.
/// Returns `None` if raw intersection count exceeds `max_spans`.
pub fn intersect_day_spans(a: &[DaySpan], b: &[DaySpan], max_spans: usize) -> Option<Vec<DaySpan>> {
    let mut out = Vec::new();
    for sa in a {
        for sb in b {
            let lo = sa.lo.max(sb.lo);
            let hi = sa.hi.min(sb.hi);
            if lo <= hi {
                if out.len() >= max_spans {
                    return None;
                }
                out.push(DaySpan { lo, hi });
            }
        }
    }
    let n = merge_day_spans(&mut out);
    out.truncate(n);
    Some(out)
}

/// `SiftColOp` numeric constants matching `src/col/api/source.h`.
pub const COL_CMP_EQ: u32 = 1;
pub const COL_CMP_LT: u32 = 3;
pub const COL_CMP_LE: u32 = 4;
pub const COL_CMP_GT: u32 = 5;
pub const COL_CMP_GE: u32 = 6;
pub const COL_CMP_IN: u32 = 7;
pub const COL_CMP_ISNULL: u32 = 9;
pub const COL_CMP_NOTNULL: u32 = 10;

/// Parses a DATE column predicate into merged [`DaySpan`]s (`parse_time_pred`).
pub fn parse_date_pred_spans(
    op: u32,
    vals: &[i64],
    date_nobegin: i64,
    date_noend: i64,
    max_spans: usize,
) -> Option<Vec<DaySpan>> {
    if vals.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(vals.len().min(max_spans));
    if op == COL_CMP_IN {
        if vals.len() > max_spans {
            return None;
        }
        for &d in vals {
            if d == date_nobegin || d == date_noend {
                return None;
            }
            out.push(DaySpan { lo: d, hi: d });
        }
    } else if vals.len() == 1 {
        let d = vals[0];
        if d == date_nobegin || d == date_noend {
            return None;
        }
        let span = match op {
            COL_CMP_EQ => DaySpan { lo: d, hi: d },
            COL_CMP_GE => DaySpan {
                lo: d,
                hi: i64::MAX,
            },
            COL_CMP_GT => DaySpan {
                lo: d.checked_add(1)?,
                hi: i64::MAX,
            },
            COL_CMP_LE => DaySpan {
                lo: i64::MIN,
                hi: d,
            },
            COL_CMP_LT => DaySpan {
                lo: i64::MIN,
                hi: d.checked_sub(1)?,
            },
            _ => return None,
        };
        out.push(span);
    } else {
        return None;
    }
    let n = merge_day_spans(&mut out);
    out.truncate(n);
    Some(out)
}

/// C-ABI mirror of `SiftScopeMonthWindow` (`col/f2/agg/scope/int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeMonthWindowC {
    pub ranged: bool,
    pub empty: bool,
    pub has_lo: bool,
    pub hi_max: bool,
    pub lo: i64,
    pub hi: i64,
    pub first: i32,
    pub last: i32,
}

/// Converts an inclusive [`DaySpan`] into a [`ScopeMonthWindowC`] (`window_from_days`).
pub const fn window_from_days(s: DaySpan, unit: i64) -> ScopeMonthWindowC {
    let lo = if s.lo == i64::MIN {
        i64::MIN
    } else {
        scope_scale_time(s.lo, unit)
    };
    let hi_max = s.hi == i64::MAX || (unit > 0 && s.hi >= i64::MAX / unit - 1);
    let hi = if hi_max {
        i64::MAX
    } else {
        scope_scale_time(s.hi + 1, unit)
    };
    let ranged = lo > i64::MIN || !hi_max;
    if !ranged {
        return ScopeMonthWindowC {
            ranged: false,
            empty: false,
            has_lo: false,
            hi_max: false,
            lo: 0,
            hi: 0,
            first: 0,
            last: 0,
        };
    }
    let has_lo = lo > i64::MIN;
    let first = if has_lo { scope_month_of(lo) } else { i32::MIN };
    let last = if !hi_max {
        scope_month_of(hi - 1)
    } else {
        i32::MAX
    };
    let empty = !hi_max && lo >= hi;
    ScopeMonthWindowC {
        ranged,
        empty,
        has_lo,
        hi_max,
        lo,
        hi,
        first,
        last,
    }
}

/// Returns `(mo_lo, mo_hi)` when `spans` covers either all time (`(NO_MONTH, NO_MONTH)`)
/// or an exact whole-month range (`month_bounds_for_ent_month`).
pub const fn month_bounds_for_ent_month(spans: &[DaySpan]) -> Option<(i32, i32)> {
    if spans.len() == 1 && spans[0].lo == i64::MIN && spans[0].hi == i64::MAX {
        return Some((SIFT_SCOPE_NO_MONTH, SIFT_SCOPE_NO_MONTH));
    }
    if spans.len() != 1 || spans[0].lo == i64::MIN || spans[0].hi == i64::MAX {
        return None;
    }
    let t_lo = scope_scale_time(spans[0].lo, USECS_PER_DAY);
    let t_hi = scope_scale_time(spans[0].hi + 1, USECS_PER_DAY);
    let m_lo = scope_month_of(t_lo);
    let m_hi = scope_month_of(t_hi - 1);
    if t_lo != scope_month_first(m_lo) || !scope_ends_by(scope_month_end(m_hi), t_hi) {
        return None;
    }
    Some((m_lo, m_hi))
}

/// Verdict of matching a dim-key tuple against a filter list.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DimFilterMatch {
    Match,
    NoMatch,
    Inexact,
}

/// Sorted int64 membership set (`SiftScopeDimSet` semantics).
#[derive(Clone, Debug, Default)]
pub struct DimSetSpec<'a> {
    pub vals: &'a [i64],
    pub has_null: bool,
    pub missing: bool,
    pub empty: bool,
}

/// Matches a single value `v` against a sorted [`DimSetSpec`] (`sift_f2_scope_dim_set_match`).
#[inline]
pub fn dim_set_match(set: &DimSetSpec<'_>, neg: bool, is_dict: bool, v: i64) -> DimFilterMatch {
    if neg && set.empty && !set.has_null {
        return DimFilterMatch::Match;
    }
    let null_sentinel = if is_dict {
        SIFT_SCOPE_DIM_DICT_NULL
    } else {
        SIFT_SCOPE_DIM_NULL
    };
    if v == null_sentinel || (neg && set.has_null) {
        return DimFilterMatch::NoMatch;
    }
    if is_dict && v == SIFT_SCOPE_DIM_DICT_UNSEEN && set.missing {
        return DimFilterMatch::Inexact;
    }
    let found = set.vals.binary_search(&v).is_ok();
    if found != neg {
        DimFilterMatch::Match
    } else {
        DimFilterMatch::NoMatch
    }
}

/// One dimension filter predicate in `TwoScopePlan`.
#[derive(Clone, Debug)]
pub struct TwoScopeDimFilter<'a> {
    pub dim: usize,
    pub op: u32,
    pub is_str: bool,
    pub ival: i64,
    pub str_code: i64,
    pub str_missing: bool,
    pub set: DimSetSpec<'a>,
}

/// Evaluates all `filters` against `keys` indexed via `dim_slot` (`dim_filters_match`).
pub(crate) fn eval_two_scope_dim_filters(
    filters: &[TwoScopeDimFilter<'_>],
    keys: &[i64],
    dim_slot: &[i32; SIFT_SCOPE_DIMS_CAP],
) -> DimFilterMatch {
    for df in filters {
        if df.dim >= SIFT_SCOPE_DIMS_CAP {
            return DimFilterMatch::NoMatch;
        }
        let slot = dim_slot[df.dim];
        if slot < 0 || (slot as usize) >= keys.len() {
            return DimFilterMatch::NoMatch;
        }
        let v = keys[slot as usize];
        if df.op == COL_CMP_IN {
            match dim_set_match(&df.set, false, df.is_str, v) {
                DimFilterMatch::Match => continue,
                other => return other,
            }
        }
        if df.is_str {
            if df.op == COL_CMP_ISNULL {
                if v != SIFT_SCOPE_DIM_DICT_NULL {
                    return DimFilterMatch::NoMatch;
                }
                continue;
            }
            if df.op == COL_CMP_NOTNULL {
                if v == SIFT_SCOPE_DIM_DICT_NULL {
                    return DimFilterMatch::NoMatch;
                }
                continue;
            }
            if v == SIFT_SCOPE_DIM_DICT_NULL {
                return DimFilterMatch::NoMatch;
            }
            if df.op == COL_CMP_EQ {
                if v == SIFT_SCOPE_DIM_DICT_UNSEEN && df.str_missing {
                    return DimFilterMatch::Inexact;
                }
                if df.str_missing || v != df.str_code {
                    return DimFilterMatch::NoMatch;
                }
            }
        } else {
            if df.op == COL_CMP_ISNULL {
                if v != SIFT_SCOPE_DIM_NULL {
                    return DimFilterMatch::NoMatch;
                }
                continue;
            }
            if df.op == COL_CMP_NOTNULL {
                if v == SIFT_SCOPE_DIM_NULL {
                    return DimFilterMatch::NoMatch;
                }
                continue;
            }
            if v == SIFT_SCOPE_DIM_NULL {
                return DimFilterMatch::NoMatch;
            }
            let ok = match df.op {
                COL_CMP_EQ => v == df.ival,
                COL_CMP_LT => v < df.ival,
                COL_CMP_LE => v <= df.ival,
                COL_CMP_GT => v > df.ival,
                COL_CMP_GE => v >= df.ival,
                _ => false,
            };
            if !ok {
                return DimFilterMatch::NoMatch;
            }
        }
    }
    DimFilterMatch::Match
}

/// Accumulated group output matching `TwoEmitGroup` scalar fields.
#[derive(Clone, Debug, Default)]
pub struct TwoScopeCollectedGroup {
    pub period_row: u32,
    pub month_bucket: i32,
    pub dim_keys: [i64; SIFT_SCOPE_DIMS_CAP],
    pub cnt: u64,
    pub avg_sum_f: f64,
    pub cnt_sum: i128,
    pub enum_sums: [i128; SIFT_SCOPE_LIST_ENUM_MAX],
    pub has_bins: bool,
    pub bin_n: [u64; 5],
    pub has_minmax: bool,
    pub min_bits: i64,
    pub max_bits: i64,
}

/// Safe Rust hash-grouped accumulator for `collect_dim_groups` and entity-month distinct dedup.
#[derive(Clone, Debug)]
pub struct TwoScopeDimCollector {
    pub out_dim_mask: u32,
    pub groups: Vec<TwoScopeCollectedGroup>,
    index: HashMap<Vec<i64>, usize>,
    last_ei: Vec<u32>,
}

/// One dim-group input record extracted from `SiftScopeDim`.
#[derive(Copy, Clone, Debug)]
pub struct DimGroupRecord<'a> {
    pub keys: &'a [i64],
    pub cnt: u64,
    pub avg_nn: u64,
    pub avg_sum_f: f64,
    pub cnt_sum: i128,
    pub enum_sums: [i128; SIFT_SCOPE_LIST_ENUM_MAX],
    pub bins: Option<[u64; 5]>,
    pub minmax: Option<(i64, i64)>,
}

#[derive(Debug)]
pub struct AddRecordArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub rec: &'a0 DimGroupRecord<'a1>,
    pub dim_slot: &'a2 [i32; SIFT_SCOPE_DIMS_CAP],
    pub str_out_dim_mask: u32,
    pub filters: &'a3 [TwoScopeDimFilter<'a4>],
    pub period_row: u32,
    pub month_bucket: i32,
    pub need_cnt: bool,
    pub used_enum_mask: u32,
}
impl TwoScopeDimCollector {
    pub fn new(out_dim_mask: u32, capacity: usize) -> Self {
        Self {
            out_dim_mask,
            groups: Vec::with_capacity(capacity),
            index: HashMap::with_capacity(capacity),
            last_ei: Vec::new(),
        }
    }

    fn extract_out_key(&self, keys: &[i64], dim_slot: &[i32; SIFT_SCOPE_DIMS_CAP]) -> Vec<i64> {
        let mut key = Vec::with_capacity(self.out_dim_mask.count_ones() as usize);
        for (d, &slot) in dim_slot.iter().enumerate() {
            if ((self.out_dim_mask >> d) & 1) != 0 && slot >= 0 {
                key.push(keys[slot as usize]);
            }
        }
        key
    }

    /// Folds one dim-group record into the collector; returns `false` on unseen dict key,
    /// inexact filter, or order-dependent NaN sum.
    pub fn add_record(
        &mut self,
        AddRecordArgs {
            rec,
            dim_slot,
            str_out_dim_mask,
            filters,
            period_row,
            month_bucket,
            need_cnt,
            used_enum_mask,
        }: AddRecordArgs<'_, '_, '_, '_, '_>,
    ) -> Result<(), bool> {
        if rec.cnt == 0 || rec.avg_nn == 0 {
            return Ok(());
        }
        for (d, &slot) in dim_slot.iter().enumerate() {
            if ((str_out_dim_mask >> d) & 1) != 0
                && slot >= 0
                && rec.keys[slot as usize] == SIFT_SCOPE_DIM_DICT_UNSEEN
            {
                return Err(false);
            }
        }
        match eval_two_scope_dim_filters(filters, rec.keys, dim_slot) {
            DimFilterMatch::Match => {}
            DimFilterMatch::NoMatch => return Ok(()),
            DimFilterMatch::Inexact => return Err(false),
        }
        let out_key = self.extract_out_key(rec.keys, dim_slot);
        let g_idx = if let Some(&idx) = self.index.get(&out_key) {
            idx
        } else {
            let idx = self.groups.len();
            let mut g = TwoScopeCollectedGroup {
                period_row,
                month_bucket,
                ..TwoScopeCollectedGroup::default()
            };
            for (d, &slot) in dim_slot.iter().enumerate() {
                if slot >= 0 {
                    g.dim_keys[d] = rec.keys[slot as usize];
                }
            }
            self.groups.push(g);
            self.index.insert(out_key, idx);
            idx
        };
        let g = &mut self.groups[g_idx];
        g.cnt = g.cnt.wrapping_add(rec.avg_nn);
        if !f8_add(&mut g.avg_sum_f, rec.avg_sum_f) {
            return Err(false);
        }
        if need_cnt {
            g.cnt_sum = g.cnt_sum.wrapping_add(rec.cnt_sum);
        }
        for (e, dst) in g.enum_sums.iter_mut().enumerate() {
            if ((used_enum_mask >> e) & 1) != 0 {
                *dst = dst.wrapping_add(rec.enum_sums[e]);
            }
        }
        if let Some(bins) = rec.bins {
            g.has_bins = true;
            for (dst, &src) in g.bin_n.iter_mut().zip(bins.iter()) {
                *dst = dst.wrapping_add(src);
            }
        }
        if let Some((mn_bits, mx_bits)) = rec.minmax {
            if !g.has_minmax {
                g.min_bits = mn_bits;
                g.max_bits = mx_bits;
                g.has_minmax = true;
            } else {
                let mn = f64::from_bits(mn_bits as u64);
                let mx = f64::from_bits(mx_bits as u64);
                let cmn = f64::from_bits(g.min_bits as u64);
                let cmx = f64::from_bits(g.max_bits as u64);
                if f8_cmp(mn, cmn).is_lt() {
                    g.min_bits = mn_bits;
                }
                if f8_cmp(mx, cmx).is_gt() {
                    g.max_bits = mx_bits;
                }
            }
        }
        Ok(())
    }

    /// Probes one entity-month dim group record and returns `Some(group_idx)` if this
    /// entity ordinal `ei_plus_1` has not yet been staged for that group.
    /// Returns `Err(false)` on an inexact filter match.
    pub fn probe_entity_group(
        &mut self,
        keys: &[i64],
        dim_slot: &[i32; SIFT_SCOPE_DIMS_CAP],
        filters: &[TwoScopeDimFilter<'_>],
        ei_plus_1: u32,
    ) -> Result<Option<usize>, bool> {
        match eval_two_scope_dim_filters(filters, keys, dim_slot) {
            DimFilterMatch::Match => {}
            DimFilterMatch::NoMatch => return Ok(None),
            DimFilterMatch::Inexact => return Err(false),
        }
        if self.last_ei.len() < self.groups.len() {
            self.last_ei.resize(self.groups.len(), 0);
        }
        let out_key = self.extract_out_key(keys, dim_slot);
        if let Some(&bi) = self.index.get(&out_key)
            && self.last_ei[bi] != ei_plus_1
        {
            self.last_ei[bi] = ei_plus_1;
            return Ok(Some(bi));
        }
        Ok(None)
    }
}

/// C-ABI 32-byte `AggAcc` (`src/agg/ffi.h`).
pub use sift_abi::ffi::CSiftAggAcc as AggAccC;

const FSUM_HI_SHIFT: u32 = 48;
const FSUM_FLAG_SHIFT: u32 = 56;
const FSUM_NAN: u64 = 1;
const FSUM_PINF: u64 = 2;
const FSUM_NINF: u64 = 4;
const FSUM_POS_ZERO: u64 = 8;

/// Bit-identical mirror of `fsum_of_double(sum, count)` (`src/agg/accumulator.h`).
pub fn fsum_of_double(sum: f64, count: i64) -> AggAccC {
    let mut a = AggAccC {
        n: count,
        v0: 0,
        v1: 0,
        aux: 0,
    };
    if count <= 0 {
        return a;
    }
    if sum.is_nan() {
        a.v0 = sum.to_bits();
        a.v1 = 0;
        a.aux = 0;
        // top = -1 => (top + 1) = 0
        a.n = ((a.n as u64 & !(0xffu64 << FSUM_HI_SHIFT)) | (FSUM_NAN << FSUM_FLAG_SHIFT)) as i64;
    } else if sum.is_infinite() {
        let flag = if sum > 0.0 { FSUM_PINF } else { FSUM_NINF };
        a.n = (a.n as u64 | (flag << FSUM_FLAG_SHIFT)) as i64;
    } else if sum != 0.0 {
        let top = sift_vec::fsum::fsum_top_of(sum);
        // cur top is -1, so raise simply sets top
        a.n = ((a.n as u64 & !(0xffu64 << FSUM_HI_SHIFT)) | (((top + 1) as u64) << FSUM_HI_SHIFT))
            as i64;
        let [d0, d1, d2] = sift_vec::fsum::fsum_split_cols(sum, top);
        a.v0 = d0 as u64;
        a.v1 = d1;
        a.aux = d2;
    } else if !sum.is_sign_negative() {
        a.n = (a.n as u64 | (FSUM_POS_ZERO << FSUM_FLAG_SHIFT)) as i64;
    }
    a
}

/// `SiftTwoAggSrc` constants matching `src/agg/expr/pg.h`.
pub use sift_abi::agg::FACT_COUNT as STWO_AGG_FACT_COUNT;
pub const STWO_AGG_FACT_NONNULL: u32 = 3;
pub const STWO_AGG_FACT_AVG: u32 = 4;
pub const STWO_AGG_ELEM_CNT_STAR: u32 = 8;
pub const STWO_AGG_BIN_COUNT: u32 = 10;
pub const STWO_AGG_DIST_ATTR: u32 = 11;

/// `SiftAggKind` constants matching `src/agg/engine.h`.
pub use sift_abi::agg::{SAGG_AVG, SAGG_COUNT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SAGG_SUM};

/// Descriptor for one outer aggregate slot in `build_group_acc`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct TwoScopeAccPlanC {
    pub agg_src: u32,
    pub agg_kind: u32,
    pub bin_mask: u8,
    pub enum_idx: i8,
}

#[derive(Debug)]
pub struct BuildOneGroupAccArgs {
    pub min_bits: i64,
    pub max_bits: i64,
}
impl BuildOneGroupAccArgs {
    #[inline(always)]
    pub fn new(min_bits: i64, max_bits: i64) -> Self {
        Self { min_bits, max_bits }
    }
}

/// Computes `AggAccC` for one outer aggregate slot from a collected group (`build_group_acc`).
pub fn build_one_group_acc(
    plan: TwoScopeAccPlanC,
    cnt: u64,
    avg_sum_f: f64,
    cnt_sum: i128,
    enum_sums: &[i128; SIFT_SCOPE_LIST_ENUM_MAX],
    bin_n: &[u64; 5],
    BuildOneGroupAccArgs { min_bits, max_bits }: BuildOneGroupAccArgs,
) -> AggAccC {
    let mut acc = AggAccC::default();
    match plan.agg_src {
        STWO_AGG_FACT_COUNT | STWO_AGG_FACT_NONNULL => {
            acc.n = cnt as i64;
        }
        STWO_AGG_FACT_AVG => {
            if plan.agg_kind == SAGG_AVG || plan.agg_kind == SAGG_SUM {
                acc = fsum_of_double(avg_sum_f, cnt as i64);
            } else {
                acc.n = cnt as i64;
                acc.v0 = if plan.agg_kind == SAGG_MIN {
                    min_bits as u64
                } else {
                    max_bits as u64
                };
            }
        }
        STWO_AGG_ELEM_CNT_STAR => {
            let s = if plan.enum_idx >= 0 && (plan.enum_idx as usize) < SIFT_SCOPE_LIST_ENUM_MAX {
                enum_sums[plan.enum_idx as usize]
            } else {
                cnt_sum
            };
            acc.n = cnt as i64;
            acc.v0 = s as u64;
            acc.v1 = (s >> 64) as i64;
        }
        STWO_AGG_BIN_COUNT => {
            let mut sum = 0u64;
            for (b, &bn) in bin_n.iter().enumerate() {
                if ((plan.bin_mask >> b) & 1) != 0 {
                    sum = sum.wrapping_add(bn);
                }
            }
            if plan.agg_kind == SAGG_SUM {
                acc.n = cnt as i64;
                acc.v0 = sum;
            } else {
                acc.n = sum as i64;
                acc.v0 = 0;
            }
        }
        _ => {}
    }
    acc
}

/// `SiftTwoBinOp` constants matching `src/agg/expr/pg.h`.
pub use sift_abi::agg::STWO_PRED_IS_NULL;
pub use sift_abi::agg::STWO_PRED_NOT_NULL;
pub const STWO_PRED_LT: u8 = 2;
pub(crate) const STWO_PRED_LE: u8 = 3;
pub(crate) const STWO_PRED_EQ: u8 = 4;
pub const STWO_PRED_GE: u8 = 5;
pub(crate) const STWO_PRED_GT: u8 = 6;
pub(crate) const STWO_PRED_NE: u8 = 7;

/// Computes the 6-bit mask of bins around `cut[0..2]` matching `ops`/`vals`
/// (`sift_f2_unnest_bin_mask` in `unnest/where.c`).
pub fn compute_bin_mask(
    cut: [f64; 2],
    ops: &[u8],
    vals: &[f64],
    is_or: bool,
    keep: u8,
) -> Option<u8> {
    let mut acc: u8 = if is_or { 0 } else { 63 };
    for (&op, &val) in ops.iter().zip(vals.iter()) {
        let m: u8 = if op == STWO_PRED_IS_NULL {
            32
        } else if op == STWO_PRED_NOT_NULL {
            31
        } else {
            let ci = if val == cut[0] {
                0
            } else if val == cut[1] {
                1
            } else {
                return None;
            };
            match op {
                STWO_PRED_LT => {
                    if ci == 0 {
                        0x01
                    } else {
                        0x07
                    }
                }
                STWO_PRED_LE => {
                    if ci == 0 {
                        0x03
                    } else {
                        0x0F
                    }
                }
                STWO_PRED_EQ => {
                    if ci == 0 {
                        0x02
                    } else {
                        0x08
                    }
                }
                STWO_PRED_GE => {
                    if ci == 0 {
                        0x1E
                    } else {
                        0x18
                    }
                }
                STWO_PRED_GT => {
                    if ci == 0 {
                        0x1C
                    } else {
                        0x10
                    }
                }
                STWO_PRED_NE => {
                    if ci == 0 {
                        0x1D
                    } else {
                        0x17
                    }
                }
                _ => return None,
            }
        };
        acc = if is_or { acc | m } else { acc & m };
    }
    Some(acc & keep)
}
