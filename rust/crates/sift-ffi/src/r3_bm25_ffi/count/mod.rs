//! Portable Rust replacement for `src/bm25/count.c` (deleted).
//!
//! Implements `sift_eval_pages`, `sift_eval_pages_ranges`, `sift_eval_count`,
//! `sift_eval_count_ranges`, and grouped INCLUDE-column count (`sift_eval_count_grouped`).

pub(crate) mod grouped;
pub(crate) mod pages;

pub use grouped::sift_rs_r3_eval_count_grouped;
pub use pages::{sift_rs_r3_eval_count_ranges, sift_rs_r3_eval_pages};
