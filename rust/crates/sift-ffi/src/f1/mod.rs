//! `sift-pg-f1` as `crate::f1`, plus the Format 1 aggregate entry points, which build on the engine ABI
//! that still lives in this crate, and the legacy module aliases.

pub use sift_pg_f1::*;

pub mod compat;
#[cfg(feature = "host-pg")]
pub mod engine;
