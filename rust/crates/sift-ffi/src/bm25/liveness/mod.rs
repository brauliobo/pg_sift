//! Portable Rust replacement for `src/bm25/liveness.c` (deleted).
//!
//! Handles segment liveness (format 1 rank-bits and format 2 live2 rows),
//! live totals/stats, dead-posting table scanning/recount, single-doc deletion,
//! and bulkdelete across PostgreSQL, SQLite, and MariaDB.

mod core;
mod dead;
mod ffi;

pub(crate) use core::{
    live2_rs, seg_live_count_rs, seg_live_rows_rs, seg_live_totals_rs, seg_page_live_rs,
    seg_page_mask_live_rs, seg_term_stats_rs,
};
pub use dead::{
    sift_rs_r3_count_dead, sift_rs_r3_seg_bulkdelete, sift_rs_r3_seg_delete_key,
    sift_rs_r3_seg_live_docs, sift_rs_r3_seg_refresh_dead,
};
pub use ffi::{
    sift_rs_r3_live2, sift_rs_r3_live2_rows, sift_rs_r3_seg_key_live, sift_rs_r3_seg_live_count,
    sift_rs_r3_seg_live_cursor, sift_rs_r3_seg_live_mask, sift_rs_r3_seg_live_rank,
    sift_rs_r3_seg_live_rows, sift_rs_r3_seg_live_stable, sift_rs_r3_seg_live_totals,
    sift_rs_r3_seg_lookup, sift_rs_r3_seg_page_live, sift_rs_r3_seg_page_mask_live,
    sift_rs_r3_seg_term_live, sift_rs_r3_seg_term_stats,
};
