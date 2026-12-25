//! Scope summary cube merging, `jsonb_each` emission, bin-band emission,
//! Top-N, and partitioned window operators (`src/col/f2/agg/scope/{merge,run_map_each,bin_band,topn,window}.c`).

use std::collections::BTreeMap;

use sift_f2_cube::shape::{
    SIFT_SCOPE_NO_MONTH, SiftScopeCubeAcc, SiftScopeLeafAgg, SiftScopeShape, f8_cmp,
};
use sift_host::SiftError;

/// Time bucketing grain for `Sift Scope Summary` queries (`ScopeTimeGrain`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum ScopeTimeGrain {
    #[default]
    All,
    Month,
    Quarter,
    Year,
}

/// Converts a 0-based month id (months since 2000-01) to its quarter id (`sift_scope_quarter_of`).
#[inline]
pub const fn scope_quarter_of(month_id: i32) -> i32 {
    month_id.div_euclid(3)
}

/// Converts a month id to its bucket id under `grain`.
#[inline]
pub const fn scope_bucket_of_month(grain: ScopeTimeGrain, month_id: i32) -> i32 {
    match grain {
        ScopeTimeGrain::All => SIFT_SCOPE_NO_MONTH,
        ScopeTimeGrain::Month => month_id,
        ScopeTimeGrain::Quarter => scope_quarter_of(month_id),
        ScopeTimeGrain::Year => month_id.div_euclid(12),
    }
}

/// Inclusive month range `[first_month, last_month]` covered by one bucket.
#[inline]
pub const fn scope_bucket_months(grain: ScopeTimeGrain, bucket: i32) -> Option<(i32, i32)> {
    match grain {
        ScopeTimeGrain::All => None,
        ScopeTimeGrain::Month => Some((bucket, bucket)),
        ScopeTimeGrain::Quarter => Some((bucket * 3, bucket * 3 + 2)),
        ScopeTimeGrain::Year => Some((bucket * 12, bucket * 12 + 11)),
    }
}

/// Inclusive month filter window (`SiftScopeMonthWindow`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ScopeMonthWindow {
    pub ranged: bool,
    pub empty: bool,
    pub first_month: i32,
    pub last_month: i32,
}

impl ScopeMonthWindow {
    pub const ALL: Self = Self {
        ranged: false,
        empty: false,
        first_month: i32::MIN,
        last_month: i32::MAX,
    };

    pub const fn months(first_month: i32, last_month: i32) -> Self {
        Self {
            ranged: true,
            empty: first_month > last_month,
            first_month,
            last_month,
        }
    }

    #[inline]
    pub const fn contains_month(self, month_id: i32) -> bool {
        if self.empty {
            return false;
        }
        !self.ranged || (month_id >= self.first_month && month_id <= self.last_month)
    }
}

/// One merged `(scope_key, bucket, cube)` output row from [`ScopeMerger`].
pub type ScopeBucketRow = (i64, i32, SiftScopeCubeAcc);

/// Merges `SiftScopeCubeAcc` slices into `(scope_key, bucket)` rolled-up cubes
/// (`SiftScopeMerge` in `scope/merge.c`).
#[derive(Clone, Debug)]
pub struct ScopeMerger {
    shape: SiftScopeShape,
    grain: ScopeTimeGrain,
    buckets: BTreeMap<(i64, i32), SiftScopeCubeAcc>,
}

impl ScopeMerger {
    pub fn new(shape: SiftScopeShape, grain: ScopeTimeGrain) -> Self {
        Self {
            shape,
            grain,
            buckets: BTreeMap::new(),
        }
    }

    /// Adds one monthly/summary cube into its target `(key, bucket)`.
    pub fn add(
        &mut self,
        key: i64,
        month_id: i32,
        cube: &SiftScopeCubeAcc,
    ) -> Result<(), SiftError> {
        let bucket = if month_id == SIFT_SCOPE_NO_MONTH {
            SIFT_SCOPE_NO_MONTH
        } else {
            scope_bucket_of_month(self.grain, month_id)
        };
        if let Some(acc) = self.buckets.get_mut(&(key, bucket)) {
            acc.merge_from(cube)?;
        } else {
            let mut acc = SiftScopeCubeAcc::new(self.shape)?;
            acc.merge_from(cube)?;
            self.buckets.insert((key, bucket), acc);
        }
        Ok(())
    }

    /// Returns merged `(scope_key, bucket, cube)` tuples in sorted order.
    pub fn finish(self) -> Vec<ScopeBucketRow> {
        self.buckets
            .into_iter()
            .map(|((k, b), acc)| (k, b, acc))
            .collect()
    }
}

/// One emitted row from `CROSS JOIN LATERAL jsonb_each(map)` over scope summary map slots
/// (`run_map_each.c`).
#[derive(Clone, Debug, PartialEq)]
pub struct ScopeMapEachRow {
    pub scope_key: i64,
    pub bucket: i32,
    pub map_key: String,
    pub nonnull_count: u64,
    pub sum_i128: i128,
    pub sum_f64: f64,
    pub is_float: bool,
}

/// Emits O(1) `jsonb_each(map)` rows for all active map-measure slots in `cube`.
pub fn emit_scope_map_each(
    scope_key: i64,
    bucket: i32,
    cube: &SiftScopeCubeAcc,
    slot_names: &[(usize, String)],
) -> Vec<ScopeMapEachRow> {
    let mut out = Vec::new();
    for (meas_idx, name) in slot_names {
        let Some(leaf) = cube.leaf.get(*meas_idx) else {
            continue;
        };
        let nn = cube.row_count.saturating_sub(leaf.nnull);
        if nn == 0 {
            continue;
        }
        let is_float = cube.shape.float_meas.test(*meas_idx as u32);
        out.push(ScopeMapEachRow {
            scope_key,
            bucket,
            map_key: name.clone(),
            nonnull_count: nn,
            sum_i128: if is_float { 0 } else { leaf.sum },
            sum_f64: if is_float { leaf.sum_f } else { 0.0 },
            is_float,
        });
    }
    out
}

/// One emitted bin-band row (`bin_idx` in `0..=4`, where `4` is the overflow band)
/// (`bin_band.c`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScopeBinBandRow {
    pub scope_key: i64,
    pub bucket: i32,
    pub bin_idx: u8,
    pub count: u64,
}

/// Emits 5-bin band counts from a [`SiftScopeLeafAgg`].
pub fn emit_scope_bin_bands(
    scope_key: i64,
    bucket: i32,
    leaf: &SiftScopeLeafAgg,
    skip_zero: bool,
) -> Vec<ScopeBinBandRow> {
    let mut out = Vec::with_capacity(5);
    for (idx, &cnt) in leaf.bin_n.iter().enumerate() {
        if skip_zero && cnt == 0 {
            continue;
        }
        out.push(ScopeBinBandRow {
            scope_key,
            bucket,
            bin_idx: idx as u8,
            count: cnt,
        });
    }
    out
}

/// Extracts a sortable `f64` metric from a scope cube for Top-N / window ranking.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScopeMetric {
    RowCount,
    SumInt(usize),
    SumFloat(usize),
    AvgInt(usize),
    AvgFloat(usize),
}

pub fn eval_scope_metric(cube: &SiftScopeCubeAcc, metric: ScopeMetric) -> Option<f64> {
    match metric {
        ScopeMetric::RowCount => Some(cube.row_count as f64),
        ScopeMetric::SumInt(m) => {
            let l = cube.leaf.get(m)?;
            let nn = cube.row_count.saturating_sub(l.nnull);
            (nn > 0).then_some(l.sum as f64)
        }
        ScopeMetric::SumFloat(m) => {
            let l = cube.leaf.get(m)?;
            let nn = cube.row_count.saturating_sub(l.nnull);
            (nn > 0).then_some(l.sum_f)
        }
        ScopeMetric::AvgInt(m) => {
            let l = cube.leaf.get(m)?;
            let nn = cube.row_count.saturating_sub(l.nnull);
            (nn > 0).then_some(l.sum as f64 / nn as f64)
        }
        ScopeMetric::AvgFloat(m) => {
            let l = cube.leaf.get(m)?;
            let nn = cube.row_count.saturating_sub(l.nnull);
            (nn > 0).then_some(l.sum_f / nn as f64)
        }
    }
}

/// Bounded Top-N selection over merged `(scope_key, bucket, cube)` rows (`scope/topn.c`).
pub fn scope_topn(
    mut rows: Vec<(i64, i32, SiftScopeCubeAcc)>,
    metric: ScopeMetric,
    desc: bool,
    nulls_first: bool,
    limit: usize,
    offset: usize,
) -> Vec<(i64, i32, SiftScopeCubeAcc)> {
    rows.sort_by(|a, b| {
        let va = eval_scope_metric(&a.2, metric);
        let vb = eval_scope_metric(&b.2, metric);
        let ord = match (va, vb) {
            (None, None) => core::cmp::Ordering::Equal,
            (None, Some(_)) => {
                if nulls_first {
                    core::cmp::Ordering::Less
                } else {
                    core::cmp::Ordering::Greater
                }
            }
            (Some(_), None) => {
                if nulls_first {
                    core::cmp::Ordering::Greater
                } else {
                    core::cmp::Ordering::Less
                }
            }
            (Some(x), Some(y)) => {
                let c = f8_cmp(x, y);
                if desc { c.reverse() } else { c }
            }
        };
        ord.then_with(|| a.0.cmp(&b.0)).then_with(|| a.1.cmp(&b.1))
    });
    rows.into_iter().skip(offset).take(limit).collect()
}

/// One window-evaluated row over a `(scope_key, bucket)` partition (`scope/window.c`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScopeWindowRow {
    pub scope_key: i64,
    pub bucket: i32,
    pub row_number: u64,
    pub rank: u64,
    pub metric_val: Option<f64>,
    pub running_sum: f64,
}

/// Evaluates partitioned `ROW_NUMBER()`, `RANK()`, and running `SUM(metric)` across
/// `(scope_key, bucket)` rows ordered by `bucket` within each `scope_key` partition.
pub fn scope_window_over_buckets(
    rows: &[(i64, i32, SiftScopeCubeAcc)],
    metric: ScopeMetric,
) -> Vec<ScopeWindowRow> {
    let mut by_key: BTreeMap<i64, Vec<(i32, &SiftScopeCubeAcc)>> = BTreeMap::new();
    for (k, b, c) in rows {
        by_key.entry(*k).or_default().push((*b, c));
    }

    let mut out = Vec::with_capacity(rows.len());
    for (key, mut part) in by_key {
        part.sort_by_key(|&(b, _)| b);
        let mut running = 0.0f64;
        let mut prev_val: Option<f64> = None;
        let mut cur_rank = 0u64;
        for (idx, (bucket, cube)) in part.into_iter().enumerate() {
            let rn = (idx as u64) + 1;
            let mv = eval_scope_metric(cube, metric);
            if idx == 0 || mv != prev_val {
                cur_rank = rn;
                prev_val = mv;
            }
            if let Some(v) = mv {
                running += v;
            }
            out.push(ScopeWindowRow {
                scope_key: key,
                bucket,
                row_number: rn,
                rank: cur_rank,
                metric_val: mv,
                running_sum: running,
            });
        }
    }
    out
}
