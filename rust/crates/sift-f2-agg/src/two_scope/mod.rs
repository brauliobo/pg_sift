//! Two-Level Scope Summary Engine (`src/col/f2/agg/two_scope/*`, `two_scope.h`).
//!
//! Serves two-level per-fact list aggregates directly from O(1) `ScopeOverlay`
//! summaries (or monthly slices) by mapping inner scope buckets into an outer
//! [`AggGroup`] joined against a typed spine key set.

pub mod exec;

pub use exec::{
    AggAccC, COLOP_EQ, COLOP_GE, COLOP_GT, COLOP_IN, COLOP_ISNULL, COLOP_LE, COLOP_LT, COLOP_NE,
    COLOP_NOTNULL, DaySpan, DimFilterMatch, DimGroupRecord, DimSetSpec, SAGG_AVG, SAGG_COUNT,
    SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SAGG_SUM, SIFT_SCOPE_DIM_DICT_NULL,
    SIFT_SCOPE_DIM_DICT_UNSEEN, SIFT_SCOPE_DIM_NULL, SIFT_SCOPE_LIST_ENUM_MAX, STWO_AGG_BIN_COUNT,
    STWO_AGG_DIST_ATTR, STWO_AGG_ELEM_CNT_STAR, STWO_AGG_FACT_AVG, STWO_AGG_FACT_COUNT,
    STWO_AGG_FACT_NONNULL, STWO_AGG_GROUPING, STWO_BOP_EQ, STWO_BOP_GE, STWO_BOP_GT,
    STWO_BOP_IS_NULL, STWO_BOP_LE, STWO_BOP_LT, STWO_BOP_NE, STWO_BOP_NOT_NULL, ScopeMonthWindowC,
    TwoScopeAccPlanC, TwoScopeCollectedGroup, TwoScopeDimCollector, TwoScopeDimFilter,
    USECS_PER_DAY, build_one_group_acc, compute_bin_mask, dim_set_match,
    eval_two_scope_dim_filters, fsum_of_double, intersect_day_spans, merge_day_spans,
    month_bounds_for_ent_month, parse_date_pred_spans, scope_ends_by, scope_scale_time,
    window_from_days,
};

use std::collections::{BTreeMap, HashMap};

use sift_agg_group::{AggCallSpec, AggGroup, AggKind, CellBatch, GroupAggState};
use sift_f2_cube::shape::{SiftScopeCubeAcc, SiftScopeNeedMask, SiftScopeShape};
use sift_f2_scope_store::ScopeOverlay;
use sift_host::{Host, SiftError};
use sift_vec::{AggAcc, AvgAcc, BatchSel, ColData, ColVec, FloatSumAcc, NanOp, VEC_LEN};

use crate::scope::{
    ScopeMonthWindow, ScopeRunSpec, ScopeTimeGrain, run_scope_monthly_slices, run_scope_summary,
};

/// Eligibility check matching `sift_agg_two_scope_eligible`.
pub fn two_scope_eligible(outer_aggs: &[AggCallSpec], has_distinct: bool) -> bool {
    if has_distinct || outer_aggs.is_empty() {
        return false;
    }
    outer_aggs.iter().all(|a| {
        a.filter_idx.is_none()
            && matches!(
                a.kind,
                AggKind::CountStar | AggKind::Count | AggKind::Sum | AggKind::Avg
            )
    })
}

/// Mapping of an outer aggregate to a scope summary measure (or row count).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TwoScopeAggMap {
    RowCount,
    MeasureCount(usize),
    MeasureSumInt(usize),
    MeasureSumFloat(usize),
    MeasureAvgInt(usize),
    MeasureAvgFloat(usize),
}

/// Execution plan for [`run_two_scope_level`] and [`run_two_scope_monthly`].
#[derive(Clone, Debug)]
pub struct TwoScopePlan {
    pub scope_keys: Vec<i64>,
    pub grain: ScopeTimeGrain,
    pub window: ScopeMonthWindow,
    pub need: SiftScopeNeedMask,
    /// Maps `scope_key` -> outer grouping key (`i64`) via spine join.
    /// When `None`, `scope_key` itself is used as the outer key.
    pub spine_key_map: Option<HashMap<i64, i64>>,
    pub agg_maps: Vec<TwoScopeAggMap>,
}

/// Statistics from executing a two-level scope summary fold.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TwoScopeStats {
    pub buckets_read: u64,
    pub buckets_matched_spine: u64,
    pub delta_mode: bool,
}

/// Runs the two-level scope summary pass over a live MVCC [`ScopeOverlay`],
/// folding O(1) inner scope cubes directly into `outer_group`.
pub fn run_two_scope_level<H: Host>(
    host: &H,
    overlay: &ScopeOverlay,
    shape: SiftScopeShape,
    plan: &TwoScopePlan,
    outer_group: &mut AggGroup,
) -> Result<TwoScopeStats, SiftError> {
    let run_spec = ScopeRunSpec {
        keys: plan.scope_keys.clone(),
        grain: plan.grain,
        window: plan.window,
        need: plan.need,
        merge_all_keys: false,
    };
    let (rows, _) = run_scope_summary(overlay, shape, &run_spec)?;
    fold_two_scope_rows(host, &rows, plan, outer_group)
}

/// Runs the two-level scope summary pass over monthly `(scope_key, month_id)` slices.
pub fn run_two_scope_monthly<H: Host>(
    host: &H,
    slices: &BTreeMap<(i64, i32), SiftScopeCubeAcc>,
    shape: SiftScopeShape,
    plan: &TwoScopePlan,
    outer_group: &mut AggGroup,
) -> Result<TwoScopeStats, SiftError> {
    let run_spec = ScopeRunSpec {
        keys: plan.scope_keys.clone(),
        grain: plan.grain,
        window: plan.window,
        need: plan.need,
        merge_all_keys: false,
    };
    let (rows, _) = run_scope_monthly_slices(slices, shape, &run_spec)?;
    fold_two_scope_rows(host, &rows, plan, outer_group)
}

fn fold_two_scope_rows<H: Host>(
    host: &H,
    rows: &[(i64, i32, SiftScopeCubeAcc)],
    plan: &TwoScopePlan,
    outer_group: &mut AggGroup,
) -> Result<TwoScopeStats, SiftError> {
    let mut stats = TwoScopeStats {
        buckets_read: rows.len() as u64,
        buckets_matched_spine: 0,
        delta_mode: false,
    };

    let aggs = outer_group.spec().aggs.clone();
    if aggs.len() != plan.agg_maps.len() {
        return Err(SiftError::InvalidParam {
            msg: format!(
                "two_scope agg_maps len {} != outer group aggs len {}",
                plan.agg_maps.len(),
                aggs.len()
            ),
        });
    }

    let mut matched: Vec<(i64, i32, &SiftScopeCubeAcc)> = Vec::new();
    for (k, b, c) in rows {
        let outer_k = match &plan.spine_key_map {
            Some(map) => {
                let Some(&mapped) = map.get(k) else {
                    continue;
                };
                mapped
            }
            None => *k,
        };
        matched.push((outer_k, *b, c));
    }
    stats.buckets_matched_spine = matched.len() as u64;

    let n_outer_keys = outer_group.spec().keys.len();
    let mut off = 0usize;
    while off < matched.len() {
        let len = (matched.len() - off).min(VEC_LEN);
        let mut k0 = Vec::with_capacity(len);
        let mut k1 = Vec::with_capacity(len);
        let mut cell_states = Vec::with_capacity(len);

        for r in 0..len {
            let (ok, b, cube) = matched[off + r];
            k0.push(ok);
            k1.push(i64::from(b));
            let mut row_st = Vec::with_capacity(aggs.len());
            for (ai, a) in aggs.iter().enumerate() {
                row_st.push(scope_cube_to_agg_state(a, plan.agg_maps[ai], cube)?);
            }
            cell_states.push(row_st);
        }

        let mut key_cols = Vec::with_capacity(n_outer_keys);
        if n_outer_keys >= 1 {
            key_cols.push(ColVec::all_valid(ColData::I64(&k0), len as u16));
        }
        if n_outer_keys >= 2 {
            key_cols.push(ColVec::all_valid(ColData::I64(&k1), len as u16));
        }

        let cb = CellBatch {
            sel: BatchSel::all(len as u16),
            cell_states,
        };
        outer_group.merge_cells(host, &key_cols, &cb)?;
        off += len;
    }

    Ok(stats)
}

fn scope_cube_to_agg_state(
    spec: &AggCallSpec,
    map: TwoScopeAggMap,
    cube: &SiftScopeCubeAcc,
) -> Result<GroupAggState, SiftError> {
    let mut st = GroupAggState::new(spec, 0, 0)?;
    match map {
        TwoScopeAggMap::RowCount => {
            st = GroupAggState::Acc(AggAcc::Count {
                count: cube.row_count as i64,
                nan_count: 0,
            });
        }
        TwoScopeAggMap::MeasureCount(m) => {
            if let Some(l) = cube.leaf.get(m) {
                let nn = cube.row_count.saturating_sub(l.nnull);
                st = GroupAggState::Acc(AggAcc::Count {
                    count: nn as i64,
                    nan_count: 0,
                });
            }
        }
        TwoScopeAggMap::MeasureSumInt(m) => {
            if let Some(l) = cube.leaf.get(m) {
                let nn = cube.row_count.saturating_sub(l.nnull);
                if nn > 0 {
                    st = if spec.arg_type == sift_vec::VecTag::Num128 {
                        GroupAggState::Acc(AggAcc::SumI128 {
                            count: nn as i64,
                            sum: l.sum,
                            nan_count: 0,
                        })
                    } else {
                        GroupAggState::Acc(AggAcc::SumI64 {
                            count: nn as i64,
                            sum: l.sum,
                            nan_count: 0,
                        })
                    };
                }
            }
        }
        TwoScopeAggMap::MeasureSumFloat(m) => {
            if let Some(l) = cube.leaf.get(m) {
                let nn = cube.row_count.saturating_sub(l.nnull);
                if nn > 0 {
                    let mut fs =
                        FloatSumAcc::new(spec.float_mode, NanOp::for_agg(false, spec.is_float4));
                    fs.add(l.sum_f)?;
                    fs.count = nn as i64;
                    st = GroupAggState::Acc(AggAcc::SumF64(fs));
                }
            }
        }
        TwoScopeAggMap::MeasureAvgInt(m) => {
            if let Some(l) = cube.leaf.get(m) {
                let nn = cube.row_count.saturating_sub(l.nnull);
                if nn > 0 {
                    st = GroupAggState::Acc(AggAcc::Avg(AvgAcc::Int {
                        count: nn as i64,
                        sum: l.sum,
                        nan_count: 0,
                    }));
                }
            }
        }
        TwoScopeAggMap::MeasureAvgFloat(m) => {
            if let Some(l) = cube.leaf.get(m) {
                let nn = cube.row_count.saturating_sub(l.nnull);
                if nn > 0 {
                    let mut fs =
                        FloatSumAcc::new(spec.float_mode, NanOp::for_agg(true, spec.is_float4));
                    fs.add(l.sum_f)?;
                    fs.count = nn as i64;
                    st = GroupAggState::Acc(AggAcc::Avg(AvgAcc::F64(fs)));
                }
            }
        }
    }
    Ok(st)
}
