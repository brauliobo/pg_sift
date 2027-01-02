//! `sift-pg-agg-plan`: the aggregate planner and the inline/lateral/exists (ILE) orchestration.
//!
//! Calls into the rest of the extension go through [`hooks`], a table `sift-ffi` registers at load.
pub use sift_pg_base::{abi, c, ffi_catch_or, ffi_guard, guard};
#[cfg(feature = "host-pg")]
pub(crate) mod ast_pg;
#[cfg(feature = "host-pg")]
pub mod hooks;
mod host_callbacks;
#[cfg(feature = "host-pg")]
pub mod ile;
pub mod pg;
pub mod plan;
#[cfg(feature = "host-pg")]
pub(crate) mod plan_path_pg;
#[cfg(feature = "host-pg")]
mod scan_methods;
