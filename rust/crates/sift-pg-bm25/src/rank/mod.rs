//! Portable Rust replacement for `src/bm25/rank/rank.c` (deleted).
//!
//! Block-level upper-bound refinement, lazy TF decoding, SIMD BM25 scoring,
//! leaf-by-leaf pruning, INCLUDE attribute filtering, dirty-block bound
//! tightening, and OR-root child skipping.

mod score;
mod terms;

pub(crate) use crate::rank::score::rank_seek_unit_pages_rs;
pub(crate) use crate::rank::score::score_block_rs;
pub use crate::rank::score::sift_rs_r3_rank_drop;
pub use crate::rank::score::sift_rs_r3_rank_end;
pub use crate::rank::score::sift_rs_r3_rank_group_floor;
pub use crate::rank::score::sift_rs_r3_rank_tied;
pub use crate::rank::score::sift_rs_r3_rank_ties;
pub(crate) use crate::rank::terms::block_live_rs;
pub(crate) use crate::rank::terms::block_terms_rs;
pub(crate) use crate::rank::terms::seg_rewind_rs;
pub(crate) use crate::rank::terms::term_locate_bound;
