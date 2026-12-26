//! Portable Rust replacement for `src/bm25/rank/rank.c` (deleted).
//!
//! Block-level upper-bound refinement, lazy TF decoding, SIMD BM25 scoring,
//! leaf-by-leaf pruning, INCLUDE attribute filtering, dirty-block bound
//! tightening, and OR-root child skipping.

mod score;
mod terms;

pub(crate) use score::{rank_seek_unit_pages_rs, score_block_rs};
pub use score::{
    sift_rs_r3_rank_drop, sift_rs_r3_rank_end, sift_rs_r3_rank_group_floor, sift_rs_r3_rank_tied,
    sift_rs_r3_rank_ties,
};
pub(crate) use terms::{block_live_rs, block_terms_rs, seg_rewind_rs, term_locate_bound};
