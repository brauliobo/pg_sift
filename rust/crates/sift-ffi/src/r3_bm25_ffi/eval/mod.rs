//! Portable Rust replacement for `src/bm25/eval/eval.c` (deleted).
//!
//! Opens `SiftIndexState`, relaxes SiftQL trees into `EvalNode` trees, resolves
//! dictionary leaves across segments, prepares phrase checks, binds `SiftPlan`,
//! and prefetches term posting blobs.

mod plan;
pub(crate) mod relax;

pub use plan::{
    sift_plan_set_attrs, sift_plan_set_filter, sift_plan_set_tidbridge, sift_plan_stats,
    sift_rs_r3_expand_tail, sift_rs_r3_plan_bind, sift_rs_r3_plan_prefetch_blobs,
    sift_rs_r3_state_open_dir, sift_rs_r3_state_query, sift_rs_r3_state_query_any,
    sift_state_close,
};
pub(crate) use relax::expand_bounded_rs;
