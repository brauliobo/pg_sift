#![forbid(unsafe_code)]
//! Format 2.0–2.5 Storage-Coupled Analytical Execution Engines (`sift-f2-agg`).
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`), zero `f32::mul_add`/`f64::mul_add`,
//! eliminating all historical C crash/corruption classes by construction:
//! - Exhaustive `SpineKeyKind::from_oid(typid)` (`DateI32` vs `TimestampI64`/`TimestamptzI64`)
//! - `'static` `OwnedColVec`-backed [`two_preagg::SharedDimCache`] keyed by
//!   `(part_gen, granule_id, col_idx, SharedSelId)` (no >16-partition UAF or mask aliasing)
//! - Typestate [`two_preagg::TwoPreaggBuilder`] -> [`two_preagg::TwoPreaggCtx`] with
//!   `Option<RangeDimState>` and `Option<&StarDim>`
//! - `BatchCol::ElidedByZoneProof` + RAII `FilterAllTrueGuard` in [`scan::arms_sink`]
//! - `Arc<DerivedListPart>` (`DerivedCubeBinding`) MVCC-validated sharing.

pub mod agg_topn;
pub mod card_fold;
pub mod col_delta;
pub mod colstat;
pub mod f2_root;
pub mod key_buf;
pub mod map_preagg;
pub mod pattern_match;
pub mod preagg;
pub mod preagg_pred;
pub mod proj;
pub mod scan;
pub mod scope;
pub mod two_preagg;
pub mod two_scope;
pub mod unnest;

pub use map_preagg::{
    MapDimLookupCache, MapRangeMonthDaySplit, MapRangeSubSpan, RangeZoneDecision,
    classify_range_zone, fold_stitched_month_day, split_range_dim_month_day,
    stitch_month_day_cells,
};
pub use preagg::{
    PreaggAggSource, PreaggFoldPlan, PreaggFoldStats, PreaggOverlayResult,
    apply_live_preagg_overlay, fold_preagg_cells, fold_soa_granule, measure_to_group_state,
    preagg_bin_count_sum, preagg_enum_count, run_preagg_part,
};
pub use proj::{
    GranuleMark, ProjCandidate, ProjChoice, ProjCostModel, ProjMerge, ProjPredOp, ProjQuery,
    ProjQueryPred, ProjRow, ProjRowStream, ProjTopK, SIFT_PROJ_VET_CACHE_SZ, SeekGranuleRange,
    SeekKeyVal, SeekPred, SeekPredKind, SortIosVetCache, SortUse, VecProjStream, choose_projection,
    cmp_proj_rows, compute_sort_use, in_seek_distinct_values, in_seek_merge_order,
    in_seek_pred_index, in_seek_stream_preds, pick_sort_projection, proj_key, query_has_in_on_leaf,
    seek_granule_range, sort_ios_can_reconstruct, sort_ios_type_ok,
};
pub use scan::{
    ArmsSinkStats, BatchRaises, ColPlanSynopsis, ColPlanSynopsisCol, ColPlanSynopsisHdr,
    GranuleScanInput, JsonbMemberOp, MemberRaiseKind, MorselUnit, SIFT_COL_SYNOPSIS_MAGIC,
    SIFT_COL_SYNOPSIS_MAX_COLS, SIFT_COL_SYNOPSIS_VERSION, SIFT_CSYN_ALL_PARTS,
    SIFT_CSYN_HAS_PREAGG, ScanArm, ScanColSpec, TopNGranulePruner, TotalsShortcutAcc, ZoneProof,
    arms_sink, build_deferred_scan_batch, decode_jsonb_member_batch, eval_pred_zone_proof,
    evaluate_granule_filter_proofs, plan_table_morsels, scan_granule_into_arms,
    scan_single_arm_granules,
};
pub use scope::{
    ScopeBinBandRow, ScopeBucketRow, ScopeMapEachRow, ScopeMerger, ScopeMetric, ScopeMonthWindow,
    ScopeRunSpec, ScopeRunStats, ScopeTimeGrain, ScopeWindowRow, emit_scope_bin_bands,
    emit_scope_map_each, eval_scope_metric, run_scope_monthly_slices, run_scope_summary,
    scope_bucket_months, scope_bucket_of_month, scope_quarter_of, scope_topn,
    scope_window_over_buckets,
};
pub use two_preagg::{
    DerivedMvccVerdict, RangeDimState, SharedDimCache, SharedDimKey, SharedSelId, SharedSelMask,
    SharedSelSpec, SpineProbeCache, StarDim, TwoPreaggBuilder, TwoPreaggCtx, TwoSharedScan,
    merge_parallel_preagg_groups, validate_derived_mvcc,
};
pub use two_scope::{
    TwoScopeAggMap, TwoScopePlan, TwoScopeStats, run_two_scope_level, run_two_scope_monthly,
    two_scope_eligible,
};
pub use unnest::{
    DictBitmaskTest, FusedUnnestArm, FusedUnnestStats, TwoStreamBatch, TwoStreamRowStats,
    UnnestArrayBatch, UnnestElemPred, UnnestStats, pull_unnest_into_group, run_fused_unnest_arms,
    run_two_stream_unnest,
};

pub use pattern_match as pred_ext;
