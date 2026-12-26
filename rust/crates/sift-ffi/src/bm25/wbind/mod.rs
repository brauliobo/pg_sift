//! Portable Rust replacement for `src/bm25/wbind.c` (deleted).
//!
//! Binds write-buffer documents to a query plan, serializes/deserializes parallel
//! `SharedBind` snapshots, computes blended IDF term weights, and scores write-buffer hits.

mod bind;
pub(crate) mod scoring;

pub(crate) use bind::{bind_wbuf_rs, import_wbuf_rs};
pub(crate) use scoring::{bind_scoring_rs, score_wbuf_rs};
pub use scoring::{
    leaf_weighed, score_wbuf, sift_rs_r3_bind_scoring, sift_rs_r3_bind_wbuf, sift_rs_r3_dir_export,
    sift_rs_r3_import_wbuf, sift_rs_r3_index_dir_export, sift_rs_r3_plan_export,
    sift_rs_r3_state_open_shared, sift_shared_dir,
};
