//! `sift-pg-agg-plan`: the aggregate planner and the inline/lateral/exists (ILE) orchestration.
//!
//! Calls into the rest of the extension go through [`hooks`], a table `sift-ffi` registers at load.

pub use sift_pg_base::abi;
pub use sift_pg_base::c;
pub use sift_pg_base::ffi_catch_or;
pub use sift_pg_base::ffi_guard;
pub use sift_pg_base::guard;
pub use sift_pg_base::try_status;

#[cfg(feature = "host-pg")]
pub mod hooks;
#[cfg(feature = "host-pg")]
pub mod ile;
pub mod pg;
pub mod plan;
