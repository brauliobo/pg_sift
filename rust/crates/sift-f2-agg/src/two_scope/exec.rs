//! Pure safe Rust execution kernels for two-level scope summaries (`src/col/f2/agg/two_scope/*`).
//!
//! Covers:
//! - Inclusive day-span sorting, merging, intersection, and predicate parsing
//! - Day-span to `ScopeDayWindow` conversion & entity-month whole-month bounds
//! - Dimension filter evaluation (INT / DICT / IN-set with SQL 3-value & unseen semantics)
//! - Two-level dim-group open-addressing hash-table accumulation & entity-month distinct dedup
//! - Outer accumulator construction
//! - Shared 5-bin predicate mask computation (`compute_bin_mask`)
//! - Range-dimension overlap pair check.

pub use crate::scope::merge_lookup::{SIFT_SCOPE_DIM_DICT_NULL, SIFT_SCOPE_DIM_DICT_UNSEEN};
use sift_abi::acc::Acc;
use std::borrow::Cow;
use std::collections::HashMap;

use sift_f2_cube::shape::{
    SIFT_SCOPE_DIMS_CAP, SIFT_SCOPE_NO_MONTH, f8_add, f8_cmp, scope_month_end, scope_month_first, scope_month_of,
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
    sift_host::sort::sort_unstable_by(&mut sp[..], &mut |a, b| a.lo.cmp(&b.lo).then_with(|| a.hi.cmp(&b.hi)));
    let mut out = 0usize;
    for i in 0..sp.len() {
        let cur = sp[i];
        if cur.lo > cur.hi {
            continue;
        }
        if out == 0 || (cur.lo != i64::MIN && sp[out - 1].hi < i64::MAX && cur.lo > sp[out - 1].hi + 1) {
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
            COL_CMP_GE => DaySpan { lo: d, hi: i64::MAX },
            COL_CMP_GT => DaySpan { lo: d.checked_add(1)?, hi: i64::MAX },
            COL_CMP_LE => DaySpan { lo: i64::MIN, hi: d },
            COL_CMP_LT => DaySpan { lo: i64::MIN, hi: d.checked_sub(1)? },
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
    let lo = if s.lo == i64::MIN { i64::MIN } else { scope_scale_time(s.lo, unit) };
    let hi_max = s.hi == i64::MAX || (unit > 0 && s.hi >= i64::MAX / unit - 1);
    let hi = if hi_max { i64::MAX } else { scope_scale_time(s.hi + 1, unit) };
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
    let last = if !hi_max { scope_month_of(hi - 1) } else { i32::MAX };
    let empty = !hi_max && lo >= hi;
    ScopeMonthWindowC { ranged, empty, has_lo, hi_max, lo, hi, first, last }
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
    pub vals: Cow<'a, [i64]>,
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
    let null_sentinel = if is_dict { SIFT_SCOPE_DIM_DICT_NULL } else { SIFT_SCOPE_DIM_NULL };
    if v == null_sentinel || (neg && set.has_null) {
        return DimFilterMatch::NoMatch;
    }
    if is_dict && v == SIFT_SCOPE_DIM_DICT_UNSEEN && set.missing {
        return DimFilterMatch::Inexact;
    }
    let found = set.vals.binary_search(&v).is_ok();
    if found != neg { DimFilterMatch::Match } else { DimFilterMatch::NoMatch }
}

/// What a filter asks of the value of a dimension.
#[derive(Clone, Debug)]
pub enum DimTest {
    Null,
    NotNull,
    In(DimSetSpec<'static>),
    /// Equal to a text of the dictionary; `None` when the dictionary does not have it.
    Text(Option<i64>),
    /// A `COL_CMP_*` comparison with an integer.
    Int(u32, i64),
}

/// A filter on one dimension of the stored groups.
#[derive(Clone, Debug)]
pub struct TwoScopeDimFilter {
    pub dim: usize,
    pub is_str: bool,
    pub test: DimTest,
}

impl TwoScopeDimFilter {
    fn matches(&self, v: i64) -> DimFilterMatch {
        let null = v == if self.is_str { SIFT_SCOPE_DIM_DICT_NULL } else { SIFT_SCOPE_DIM_NULL };
        let matched = match &self.test {
            DimTest::In(set) => return dim_set_match(set, false, self.is_str, v),
            DimTest::Null => null,
            DimTest::NotNull => !null,
            _ if null => false,
            DimTest::Text(None) if v == SIFT_SCOPE_DIM_DICT_UNSEEN => return DimFilterMatch::Inexact,
            DimTest::Text(code) => *code == Some(v),
            DimTest::Int(op, value) => match *op {
                COL_CMP_EQ => v == *value,
                COL_CMP_LT => v < *value,
                COL_CMP_LE => v <= *value,
                COL_CMP_GT => v > *value,
                COL_CMP_GE => v >= *value,
                _ => false,
            },
        };
        if matched { DimFilterMatch::Match } else { DimFilterMatch::NoMatch }
    }
}

/// One output group with the sums that every outer aggregate is made from.
#[derive(Clone, Debug, Default)]
pub struct TwoScopeCollectedGroup {
    pub period_row: u32,
    pub month_bucket: i32,
    pub dim_keys: [i64; SIFT_SCOPE_DIMS_CAP],
    pub cnt: u64,
    pub avg_sum_f: f64,
    pub cnt_sum: i128,
    pub enum_sums: [i128; SIFT_SCOPE_LIST_ENUM_MAX],
    pub bin_n: [u64; 5],
    pub minmax: Option<(i64, i64)>,
}

/// Which stored groups count, and which dimensions tell the output groups apart.
#[derive(Copy, Clone, Debug)]
pub struct TwoScopeGrouping<'p> {
    pub out_dims: u32,
    pub text_dims: u32,
    pub filters: &'p [TwoScopeDimFilter],
    pub period_row: u32,
    pub month_bucket: i32,
}

/// The stored groups do not hold the exact answer.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Inexact;

/// Folds stored groups into output groups and finds each member once in each of them.
#[derive(Debug)]
pub struct TwoScopeDimCollector<'p> {
    pub groups: Vec<TwoScopeCollectedGroup>,
    grouping: TwoScopeGrouping<'p>,
    index: HashMap<[i64; SIFT_SCOPE_DIMS_CAP], usize>,
    last_member: Vec<usize>,
}

/// The measures of one stored group.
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

impl<'p> TwoScopeDimCollector<'p> {
    /// The memory of one output group with its place in the index.
    pub const GROUP_BYTES: usize =
        size_of::<TwoScopeCollectedGroup>() + 2 * size_of::<([i64; SIFT_SCOPE_DIMS_CAP], usize)>();

    pub fn new(grouping: TwoScopeGrouping<'p>, capacity: usize) -> Self {
        Self {
            groups: Vec::with_capacity(capacity),
            grouping,
            index: HashMap::with_capacity(capacity),
            last_member: Vec::new(),
        }
    }

    /// The output key of a stored group; `None` when a filter leaves the group out.
    fn output_key(
        &self,
        keys: &[i64],
        dim_slot: &[i32; SIFT_SCOPE_DIMS_CAP],
    ) -> Result<Option<[i64; SIFT_SCOPE_DIMS_CAP]>, Inexact> {
        let value = |d: usize| keys.get(usize::try_from(*dim_slot.get(d)?).ok()?).copied();
        let mut out = [0; SIFT_SCOPE_DIMS_CAP];
        for (d, out) in out.iter_mut().enumerate().filter(|(d, _)| self.grouping.out_dims >> d & 1 != 0) {
            *out = value(d).ok_or(Inexact)?;
            if self.grouping.text_dims >> d & 1 != 0 && *out == SIFT_SCOPE_DIM_DICT_UNSEEN {
                return Err(Inexact);
            }
        }
        for filter in self.grouping.filters {
            match filter.matches(value(filter.dim).ok_or(Inexact)?) {
                DimFilterMatch::Match => {}
                DimFilterMatch::NoMatch => return Ok(None),
                DimFilterMatch::Inexact => return Err(Inexact),
            }
        }
        Ok(Some(out))
    }

    /// Folds one stored group. A text the dictionary has not seen and a sum whose NaN depends on the order are inexact.
    pub fn add_record(
        &mut self,
        rec: &DimGroupRecord<'_>,
        dim_slot: &[i32; SIFT_SCOPE_DIMS_CAP],
    ) -> Result<(), Inexact> {
        if rec.cnt == 0 || rec.avg_nn == 0 {
            return Ok(());
        }
        let Some(dim_keys) = self.output_key(rec.keys, dim_slot)? else {
            return Ok(());
        };
        let TwoScopeGrouping { period_row, month_bucket, .. } = self.grouping;
        let at = *self.index.entry(dim_keys).or_insert_with(|| {
            self.groups.push(TwoScopeCollectedGroup { period_row, month_bucket, dim_keys, ..Default::default() });
            self.groups.len() - 1
        });
        let g = &mut self.groups[at];
        g.cnt = g.cnt.wrapping_add(rec.avg_nn);
        if !f8_add(&mut g.avg_sum_f, rec.avg_sum_f) {
            return Err(Inexact);
        }
        g.cnt_sum = g.cnt_sum.wrapping_add(rec.cnt_sum);
        g.enum_sums.iter_mut().zip(rec.enum_sums).for_each(|(sum, part)| *sum = sum.wrapping_add(part));
        g.bin_n.iter_mut().zip(rec.bins.unwrap_or_default()).for_each(|(n, part)| *n = n.wrapping_add(part));
        g.minmax = match (g.minmax, rec.minmax) {
            (Some((min, max)), Some((lo, hi))) => {
                let f8 = |bits: i64| f64::from_bits(bits as u64);
                let min = if f8_cmp(f8(lo), f8(min)).is_lt() { lo } else { min };
                let max = if f8_cmp(f8(hi), f8(max)).is_gt() { hi } else { max };
                Some((min, max))
            }
            (kept, new) => kept.or(new),
        };
        Ok(())
    }

    /// The output group of a stored group of member `member`, counted from one, unless it has that member already.
    pub fn probe_entity_group(
        &mut self,
        keys: &[i64],
        dim_slot: &[i32; SIFT_SCOPE_DIMS_CAP],
        member: usize,
    ) -> Result<Option<usize>, Inexact> {
        let key = self.output_key(keys, dim_slot)?;
        let Some(&at) = key.and_then(|key| self.index.get(&key)) else {
            return Ok(None);
        };
        self.last_member.resize(self.groups.len(), 0);
        let last = core::mem::replace(&mut self.last_member[at], member);
        Ok((last != member).then_some(at))
    }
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
#[derive(Copy, Clone, Debug, Default)]
pub struct TwoScopeAccPlanC {
    pub agg_src: u32,
    pub agg_kind: u32,
    pub bin_mask: u8,
    pub enum_idx: i8,
}

/// The state of one outer aggregate for a collected group.
pub fn build_one_group_acc(plan: TwoScopeAccPlanC, g: &TwoScopeCollectedGroup) -> Acc {
    let n = g.cnt as i64;
    let (min, max) = g.minmax.unwrap_or_default();
    match plan.agg_src {
        STWO_AGG_FACT_COUNT | STWO_AGG_FACT_NONNULL => Acc { n, ..Acc::default() },
        STWO_AGG_FACT_AVG => match plan.agg_kind {
            SAGG_AVG | SAGG_SUM => Acc::of_f64_sum(g.avg_sum_f, n),
            SAGG_MIN => Acc { n, v0: min as u64, ..Acc::default() },
            _ => Acc { n, v0: max as u64, ..Acc::default() },
        },
        STWO_AGG_ELEM_CNT_STAR => {
            let of_enum = usize::try_from(plan.enum_idx).ok().and_then(|e| g.enum_sums.get(e));
            let sum = *of_enum.unwrap_or(&g.cnt_sum);
            Acc { n, v0: sum as u64, v1: (sum >> 64) as i64, ..Acc::default() }
        }
        STWO_AGG_BIN_COUNT => {
            let in_mask = g.bin_n.iter().enumerate().filter(|(bin, _)| plan.bin_mask >> bin & 1 != 0);
            let sum = in_mask.fold(0u64, |sum, (_, n)| sum.wrapping_add(*n));
            if plan.agg_kind == SAGG_SUM {
                Acc { n, v0: sum, ..Acc::default() }
            } else {
                Acc { n: sum as i64, ..Acc::default() }
            }
        }
        _ => Acc::default(),
    }
}

pub use sift_abi::agg::{
    STWO_PRED_EQ, STWO_PRED_GE, STWO_PRED_GT, STWO_PRED_IS_NULL, STWO_PRED_LE, STWO_PRED_LT, STWO_PRED_NE,
    STWO_PRED_NOT_NULL,
};

/// Computes the 6-bit mask of bins around `cut[0..2]` matching `ops`/`vals`
/// (`sift_f2_unnest_bin_mask` in `unnest/where.c`).
pub fn compute_bin_mask(cut: [f64; 2], ops: &[u8], vals: &[f64], is_or: bool, keep: u8) -> Option<u8> {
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
