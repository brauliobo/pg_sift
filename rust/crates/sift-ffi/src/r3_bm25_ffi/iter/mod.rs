//! Portable Rust replacement for `src/bm25/iter.c` (deleted).
//!
//! Builds per-segment codec cursor trees (`seg_cursor`, `seg_rank_cursor`) and
//! iterates matching documents in heap page order (`SiftMatchIter`).

mod cursor;
mod match_iter;

pub(crate) use cursor::seg_cursor_rs;
pub use cursor::{sift_rs_r3_eval_seg_cursor, sift_rs_r3_seg_rank_cursor};
pub use match_iter::{
    filter_page_mask, iter_filter_sb, sift_iter_end, sift_iter_ranges, sift_rs_r3_iter_begin,
    sift_rs_r3_iter_find_sb, sift_rs_r3_iter_next,
};
pub(crate) use match_iter::{iter_begin_rs, iter_find_sb_rs, iter_next_rs};
