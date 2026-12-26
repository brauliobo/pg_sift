//! `sift-pg-table`: the table access method, columnar AM glue, column API, row packing and locking,
//! Format 2 column deltas and table engines, and their PostgreSQL leaves.

pub use sift_pg_base::{abi, c_host, ffi_catch_or, ffi_guard, guard, pg, try_status};

pub mod host;
pub mod types;

#[cfg(feature = "host-pg")]
pub mod am;
#[cfg(feature = "host-pg")]
pub mod cd;
pub mod col;
#[cfg(feature = "host-pg")]
pub mod col_am;
pub mod col_delta_abi;
pub mod common;
pub mod compat;
#[cfg(feature = "host-pg")]
pub mod f2;
pub mod host_helpers;
#[cfg(feature = "host-pg")]
pub mod lock;
#[cfg(feature = "host-pg")]
pub mod pg_leaf;
#[cfg(feature = "host-pg")]
pub mod row;
