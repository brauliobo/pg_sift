//! Aggregates from the counts, sums and extremes that a unit stores for its groups.
use crate::abi::ws::SiftSrcUnitAggC;
pub use crate::abi::ws::SiftStrViewC;
use crate::engine::pg::preagg_pred::{linear_acc, sift_f1_sum_acc};
use crate::engine::pred::Pred;
use crate::engine::stored::{Groups, Measure};
use core::ffi::c_int;
use sift_abi::acc::Acc;
use sift_abi::agg::SIFT_VEC_LEN;
use sift_abi::agg::{SAGG_AVG, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SAGG_SUM};
use sift_f1_col::engine::preagg_eval::CubeAggMeta;
use sift_host::SiftError;
use sift_pg_agg_exec::cube_approx::CSiftAggLinear;

/// An aggregate that stored groups can answer.
#[derive(Clone, Debug)]
pub(crate) struct CubeAggregate {
    pub(crate) kind: c_int,
    /// The measure of its leaf in the groups at hand, negative when their counts are enough.
    pub(crate) slot: c_int,
    pub(crate) leaf: c_int,
    pub(crate) is_float: bool,
    pub(crate) is_text: bool,
    pub(crate) sketch: bool,
    pub(crate) linear: Option<CSiftAggLinear>,
    pub(crate) filter: Vec<Pred>,
}
impl CubeAggregate {
    pub(crate) const fn is(&self, kind: u32) -> bool {
        self.kind as u32 == kind
    }
    pub(crate) const fn meta(&self) -> CubeAggMeta {
        CubeAggMeta {
            kind: self.kind,
            leaf: self.leaf,
            is_float: self.is_float,
            linear: self.linear.is_some(),
            sketch: self.sketch,
        }
    }
    /// The state for one group, or none when its sum does not fit.
    fn of_group(&self, h: &Groups<'_>, group: usize) -> Result<Option<Acc>, SiftError> {
        let (mut acc, count) = (Acc::default(), i64::from(h.count[group]));
        for test in &self.filter {
            if !test.passes(h, group)? {
                return Ok(Some(acc));
            }
        }
        if self.is(SAGG_COUNT_DISTINCT) {
            return Ok(Some(acc));
        }
        if self.is(SAGG_COUNT_STAR) {
            acc.n = count;
            return Ok(Some(acc));
        }
        if self.slot < 0 && self.linear.is_none() {
            acc.n = if h.is_null(group) { 0 } else { count };
            return Ok(Some(acc));
        }
        let m = &h.measures[self.slot as usize];
        let n = i64::from(m.nn[group]);
        if let Some(linear) = &self.linear {
            let (lo, hi) = (at(m.min, group), at(m.max, group));
            return Ok(linear_acc(linear, n, m.sum_at(group), lo, hi));
        }
        measured(m, self.kind, self.is_float, n, group, &mut acc);
        Ok(Some(acc))
    }
    /// The state for all rows of a unit, or none when what it stores is not enough.
    pub(crate) fn of_unit(&self, zone: &SiftSrcUnitAggC, nrow: i64) -> Option<Acc> {
        if zone.nvals != nrow || zone.loose {
            return None;
        }
        let (mut acc, n) = (Acc::default(), zone.nvals - zone.nnull);
        let sum = (i128::from(zone.sum[1] as i64) << 64) | i128::from(zone.sum[0]);
        if let Some(linear) = &self.linear {
            return (n == 0 || (zone.has_sums && zone.has_minmax))
                .then(|| linear_acc(linear, n, sum, zone.min, zone.max))
                .flatten();
        }
        if self.is(SAGG_COUNT) {
            acc.n = n;
        } else if self.is(SAGG_SUM) || self.is(SAGG_AVG) {
            if n > 0 && !self.is_float && !zone.has_sums {
                return None;
            }
            sift_f1_sum_acc(self.is_float, n, sum, zone.sum_f, &mut acc);
        } else {
            if n > 0 && !zone.has_minmax {
                return None;
            }
            let (ints, floats) = ((zone.min, zone.max), (zone.min_f, zone.max_f));
            extreme_acc(self.is_float, self.is(SAGG_MIN), n, ints, floats, &mut acc);
        }
        Some(acc)
    }
}

fn at<T: Copy + Default>(values: Option<&[T]>, group: usize) -> T {
    values.map_or_else(T::default, |values| values[group])
}
fn extreme_acc(is_float: bool, min: bool, n: i64, ints: (i64, i64), floats: (f64, f64), out: &mut Acc) {
    out.n = n;
    if n == 0 {
        return;
    }
    out.v0 = match (is_float, min) {
        (true, true) => floats.0.to_bits(),
        (true, false) => floats.1.to_bits(),
        (false, true) => ints.0 as u64,
        (false, false) => ints.1 as u64,
    };
}
/// The count, sum or extreme of a group from the measure of its column.
pub(crate) fn measured(m: &Measure<'_>, kind: c_int, is_float: bool, n: i64, group: usize, out: &mut Acc) {
    let kind = kind as u32;
    if kind == SAGG_COUNT {
        out.n = n;
    } else if kind == SAGG_MIN || kind == SAGG_MAX {
        let (ints, floats) = ((at(m.min, group), at(m.max, group)), (at(m.minf, group), at(m.maxf, group)));
        extreme_acc(is_float, kind == SAGG_MIN, n, ints, floats, out);
    } else {
        let (int, float) = if is_float { (0, at(m.sumf, group)) } else { (m.sum_at(group), 0.0) };
        sift_f1_sum_acc(is_float, n, int, float, out);
    }
}

/// Where the groups of a fold go: which ones, under which key, and what to do with a full batch.
pub(crate) trait GroupFold {
    fn keeps(&self, group: usize) -> Result<bool, SiftError>;
    fn put(&mut self, group: usize, row: usize) -> Result<(), SiftError>;
    fn flush(&mut self, states: &[Acc], n: usize) -> Result<(), SiftError>;
}
/// Folds the groups of `h`. False, before any group is merged, when a sum does not fit.
pub(crate) fn fold_groups(
    aggregates: &[CubeAggregate],
    h: &Groups<'_>,
    states: &mut [Acc],
    fold: &mut impl GroupFold,
) -> Result<bool, SiftError> {
    let live = || h.count.iter().enumerate().filter(|&(_, &count)| count > 0).map(|(group, _)| group);
    for group in live() {
        for aggregate in aggregates {
            if aggregate.of_group(h, group)?.is_none() {
                return Ok(false);
            }
        }
    }
    let mut n = 0;
    for group in live() {
        if !fold.keeps(group)? {
            continue;
        }
        fold.put(group, n)?;
        for (aggregate, state) in aggregates.iter().zip(&mut states[n * aggregates.len()..]) {
            *state = aggregate.of_group(h, group)?.unwrap_or_default();
        }
        n += 1;
        if n == SIFT_VEC_LEN {
            fold.flush(states, n)?;
            n = 0;
        }
    }
    if n > 0 {
        fold.flush(states, n)?;
    }
    Ok(true)
}
