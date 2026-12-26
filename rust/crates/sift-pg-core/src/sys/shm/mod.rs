//! Shared-memory and host leaf modules with no domain dependency.

pub mod bm25_eval_par;
#[cfg(feature = "host-pg")]
pub mod bm25_pg_rest;
pub mod bm25_runs;
#[cfg(feature = "host-pg")]
pub mod col_am_rest;
#[cfg(feature = "host-pg")]
pub mod tbl_vac_runs;
