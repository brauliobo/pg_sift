//! Shared-memory and host leaf modules with no domain dependency.

#[cfg(feature = "host-pg")]
pub mod bm25_cache;
pub mod bm25_eval_par;
pub mod bm25_runs;
#[cfg(feature = "host-pg")]
pub mod col_track;
#[cfg(feature = "host-pg")]
pub mod tbl_vac_runs;
