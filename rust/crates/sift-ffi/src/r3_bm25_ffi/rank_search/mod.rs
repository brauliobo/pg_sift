//! Portable Rust replacement for `src/bm25/rank/search.c` (deleted).
//!
//! Runs best-first ranked searches (batched BMW, streamed MaxScore/conjunctive,
//! parallel shared threshold + hit merge, tie handling, spill-to-disk, HOT chain
//! resolution, and adaptive `k` growth).

mod driver;
mod topk;

pub use driver::{
    sift_rank_next_k, sift_rs_r3_rank_dead_tid, sift_rs_r3_rank_feedback,
    sift_rs_r3_rank_max_score, sift_rs_r3_rank_next, sift_rs_r3_rank_reopen,
};
