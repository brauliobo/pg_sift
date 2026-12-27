//! `sift-pg-table`: the table access method, columnar AM glue, column API, row packing and locking,
//! Format 2 column deltas and table engines, and their PostgreSQL leaves.

pub use sift_pg_base::abi;
pub use sift_pg_base::c;
pub use sift_pg_base::ffi_catch_or;
pub use sift_pg_base::ffi_guard;
pub use sift_pg_base::guard;
pub use sift_pg_base::pg;
pub use sift_pg_base::try_status;

#[cfg(feature = "host-pg")]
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
pub mod col_delta_fold_group;
pub mod common;
#[cfg(feature = "host-pg")]
pub mod f2;
pub mod ffi_exports;
pub mod host_helpers;
#[cfg(feature = "host-pg")]
pub mod leaf;
#[cfg(feature = "host-pg")]
pub mod lock;
#[cfg(feature = "host-pg")]
pub mod row;

pub use ffi_exports as compat;
