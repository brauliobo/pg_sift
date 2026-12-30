//! Format 1 engine: segments, directory store, scans, DML, maintenance and their PostgreSQL C-ABI.
//!
//! `f1 ⊥ f2`: the manifest depends on no `sift-f2-*` crate.
#[cfg(feature = "host-pg")]
pub(crate) use sift_pg_base::try_status;
pub(crate) use sift_pg_base::{c, guard};
pub mod abi;
#[cfg(feature = "host-pg")]
pub(crate) use sift_pg_agg_exec::compat::execution_kernels;
#[cfg(feature = "host-pg")]
pub(crate) use sift_pg_base::pg;
#[cfg(feature = "host-pg")]
pub(crate) use sift_pg_bm25 as bm25;
#[cfg(feature = "host-pg")]
pub(crate) mod col;
#[cfg(feature = "host-pg")]
pub(crate) use sift_pg_core::{codec_policy, kll, shred};
pub(crate) use sift_pg_table as table;
#[cfg(feature = "host-pg")]
pub mod amscan;
#[cfg(feature = "host-pg")]
pub mod build;
pub mod common;
#[cfg(feature = "host-pg")]
pub mod conn;
pub mod consts;
pub mod core;
pub mod dml;
#[cfg(feature = "host-pg")]
pub mod engine;
pub mod host;
mod host_callbacks;
#[cfg(feature = "host-pg")]
pub mod keycols;
#[cfg(feature = "host-pg")]
pub mod ks;
#[cfg(feature = "host-pg")]
pub mod lane;
#[cfg(feature = "host-pg")]
pub mod leaf;
#[cfg(feature = "host-pg")]
pub mod maint;
#[cfg(feature = "host-pg")]
pub mod order;
pub mod pagg;
#[cfg(feature = "host-pg")]
pub mod reader;
#[cfg(feature = "host-pg")]
pub mod root;
#[cfg(feature = "host-pg")]
pub mod scan;
#[cfg(feature = "host-pg")]
pub mod scope;
#[cfg(feature = "host-pg")]
pub mod seg;
#[cfg(feature = "host-pg")]
pub mod seg_write;
#[cfg(feature = "host-pg")]
pub mod store;
#[cfg(feature = "host-pg")]
pub mod store_run;
#[cfg(feature = "host-pg")]
pub mod tomb;
#[cfg(feature = "host-pg")]
pub mod track;
#[cfg(feature = "host-pg")]
pub mod wbuf;
