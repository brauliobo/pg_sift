//! Sorted Projection Selection, Seek, IN-Seek, Merge & Index-Only Sort
//! (`src/col/f2/agg/proj/*`).

pub mod choose;
pub mod merge;
pub mod sort_exec;

pub use choose::ProjPredOp;
pub use merge::{SIFT_PROJ_VET_CACHE_SZ, sort_ios_type_ok};
pub use sort_exec::{
    DrainPartCandidate, FirstKeyIntPred, ProjKeyClass, SPO_EQ, SPO_GE, SPO_LE, SPO_LT,
    first_key_bounds, limit_rows, proj_cell_kind_of, proj_key_class_of, proj_part_binary_search,
    proj_query_pred_classify, rest_leaves_union, sort_drain_candidates, vet_cache_idx,
};
