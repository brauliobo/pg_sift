//! Sorted Projection Selection, Seek, IN-Seek, Merge & Index-Only Sort
//! (`src/col/f2/agg/proj/*`).

pub mod choose;
pub mod merge;
pub mod seek;
pub mod sort_exec;

pub use choose::{
    ProjCandidate, ProjChoice, ProjCostModel, ProjPredOp, ProjQuery, ProjQueryPred, SortUse,
    choose_projection, compute_sort_use, pick_sort_projection,
};
pub use merge::{
    ProjMerge, ProjRow, ProjRowStream, ProjTopK, SIFT_PROJ_VET_CACHE_SZ, SortIosVetCache,
    VecProjStream, cmp_proj_rows, sort_ios_can_reconstruct, sort_ios_type_ok,
};
pub use seek::{
    GranuleMark, SeekGranuleRange, SeekKeyVal, SeekPred, SeekPredKind, in_seek_distinct_values,
    in_seek_merge_order, in_seek_pred_index, in_seek_stream_preds, proj_key, query_has_in_on_leaf,
    seek_granule_range,
};
pub use sort_exec::{
    DEFAULT_EQ_SEL, DEFAULT_INEQ_SEL, DrainPartCandidate, FirstKeyIntPred, ProjKeyClass, SAGG_P_EQ,
    SAGG_P_IN, SAGG_P_NE, SAGG_P_RANGE, SPO_EQ, SPO_GE, SPO_GT, SPO_IN, SPO_LE, SPO_LT, SPO_NE,
    first_key_bounds, limit_rows, proj_cell_kind_of, proj_key_class_of, proj_part_binary_search,
    proj_query_pred_classify, rest_leaves_union, sort_drain_candidates, vet_cache_idx,
};
