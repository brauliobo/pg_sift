//! Groups of array elements from a stored rollup of a list.
use crate::engine::preagg_orch::measured;
use crate::engine::stored::Rollup;
use crate::engine::unnest_driver::ElementAggregate;
use core::ffi::c_int;
use sift_abi::acc::Acc;
use sift_abi::agg::{
    SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SIFT_VEC_LEN, SVEC_I64, SVEC_STRVIEW,
};
use sift_host::SiftError;
use sift_pg_base::abi::consts_shared::SAGG_SRC_ELEM;

/// Where an aggregate takes its value for a tuple from.
#[derive(Copy, Clone, Debug)]
pub(crate) enum Source {
    Rows,
    /// The rows with a value in this dimension.
    Present(usize),
    Measure(usize),
}
/// The dimension of each element column that is grouped by, and the source of each aggregate.
#[derive(Debug)]
pub(crate) struct RollupBinding {
    pub(crate) dims: Vec<Option<usize>>,
    pub(crate) sources: Vec<Source>,
}

/// Finds the columns and aggregates of a query in `rollup`, or none when it lacks one.
pub(crate) fn bind_rollup(
    rollup: &Rollup<'_>,
    grouped: u64,
    leaves: &[c_int],
    types: &[c_int],
    aggregates: &[ElementAggregate],
) -> Option<RollupBinding> {
    let find_dim = |leaf: c_int| rollup.dims.iter().position(|dim| dim.leaf == leaf);
    let column = |(e, (&leaf, &kind)): (usize, (&c_int, &c_int))| {
        if (grouped >> e) & 1 == 0 {
            return Some(None);
        }
        let (dim, text) = (find_dim(leaf)?, kind as u32 == SVEC_STRVIEW);
        let fits = (text || kind as u32 == SVEC_I64) && rollup.dims[dim].dict.is_some() == text;
        fits.then_some(Some(dim))
    };
    let source = |aggregate: &ElementAggregate| {
        let kind = aggregate.kind as u32;
        if kind == SAGG_COUNT_STAR {
            return Some(Source::Rows);
        }
        if kind == SAGG_COUNT_DISTINCT || aggregate.src != SAGG_SRC_ELEM as c_int {
            return None;
        }
        let leaf = *leaves.get(aggregate.slot as usize).filter(|&&leaf| leaf >= 0)?;
        if kind == SAGG_COUNT
            && let Some(dim) = find_dim(leaf)
        {
            return Some(Source::Present(dim));
        }
        let at = rollup.measures.iter().position(|m| m.leaf == leaf)?;
        let m = &rollup.measures[at];
        let kept = match (kind, aggregate.is_f64) {
            (SAGG_COUNT, _) => true,
            (SAGG_MIN | SAGG_MAX, true) => m.minf.is_some() && m.maxf.is_some(),
            (SAGG_MIN | SAGG_MAX, false) => m.min.is_some() && m.max.is_some(),
            (_, true) => m.sumf.is_some(),
            (_, false) => m.sum.is_some(),
        };
        kept.then_some(Source::Measure(at))
    };
    Some(RollupBinding {
        dims: leaves.iter().zip(types).enumerate().map(column).collect::<Option<_>>()?,
        sources: aggregates.iter().map(source).collect::<Option<_>>()?,
    })
}

/// Takes the tuples of a rollup: the value of each grouped column, then a full batch with the states of its aggregates.
pub(crate) trait TupleSink {
    fn put(&mut self, column: usize, row: usize, dim: usize, code: i64) -> Result<(), SiftError>;
    fn flush(&mut self, states: &[Acc], n: usize) -> Result<(), SiftError>;
}
pub(crate) fn fold_tuples(
    rollup: &Rollup<'_>,
    bound: &RollupBinding,
    aggregates: &[ElementAggregate],
    states: &mut [Acc],
    sink: &mut impl TupleSink,
) -> Result<(), SiftError> {
    let mut n = 0;
    for (tuple, &count) in rollup.count.iter().enumerate().filter(|&(_, &count)| count > 0) {
        for (column, dim) in bound.dims.iter().enumerate() {
            let Some(dim) = *dim else { continue };
            if let Some(code) = rollup.dims[dim].code(tuple) {
                sink.put(column, n, dim, code)?;
            }
        }
        let row = &mut states[n * aggregates.len()..];
        for ((aggregate, source), out) in aggregates.iter().zip(&bound.sources).zip(row) {
            *out = Acc::default();
            match *source {
                Source::Rows => out.n = i64::from(count),
                Source::Present(dim) if rollup.dims[dim].code(tuple).is_none() => {}
                Source::Present(_) => out.n = i64::from(count),
                Source::Measure(at) => {
                    let m = &rollup.measures[at];
                    measured(m, aggregate.kind, aggregate.is_f64, i64::from(m.nn[tuple]), tuple, out);
                }
            }
        }
        n += 1;
        if n == SIFT_VEC_LEN {
            sink.flush(states, n)?;
            n = 0;
        }
    }
    if n > 0 { sink.flush(states, n) } else { Ok(()) }
}
