//! Two-Level Scope Summary Engine (`src/col/f2/agg/two_scope/*`, `two_scope.h`).
//!
//! Serves two-level per-fact list aggregates directly from O(1) `ScopeOverlay`
//! summaries (or monthly slices) by mapping inner scope buckets into an outer
//! [`AggGroup`] joined against a typed spine key set.

pub mod exec;

pub(crate) use exec::scope_ends_by;
pub use exec::{
    AggAccC, COLOP_EQ, COLOP_GE, COLOP_GT, COLOP_IN, COLOP_ISNULL, COLOP_LE, COLOP_LT,
    COLOP_NOTNULL, DaySpan, DimFilterMatch, DimGroupRecord, DimSetSpec, SAGG_AVG, SAGG_COUNT,
    SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SAGG_SUM, SIFT_SCOPE_DIM_DICT_NULL,
    SIFT_SCOPE_DIM_DICT_UNSEEN, SIFT_SCOPE_DIM_NULL, SIFT_SCOPE_LIST_ENUM_MAX, STWO_AGG_BIN_COUNT,
    STWO_AGG_DIST_ATTR, STWO_AGG_ELEM_CNT_STAR, STWO_AGG_FACT_AVG, STWO_AGG_FACT_COUNT,
    STWO_AGG_FACT_NONNULL, STWO_BOP_GE, STWO_BOP_IS_NULL, STWO_BOP_LT, STWO_BOP_NOT_NULL,
    ScopeMonthWindowC, TwoScopeAccPlanC, TwoScopeDimCollector, TwoScopeDimFilter, USECS_PER_DAY,
    build_one_group_acc, compute_bin_mask, dim_set_match, fsum_of_double, intersect_day_spans,
    merge_day_spans, month_bounds_for_ent_month, parse_date_pred_spans, window_from_days,
};
