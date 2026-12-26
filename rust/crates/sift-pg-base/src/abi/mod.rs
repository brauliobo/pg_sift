//! Canonical shared C-ABI constants and `#[repr(C)]` layout mirrors for the `sift-pg-*` crates.
//!
//! Single source of truth for PostgreSQL and Sift C-ABI definitions shared across
//! FFI modules (verified against C headers by `scripts/check/rust-abi.py --sigs`).

pub mod consts;
pub mod consts_shared;
pub mod engine;
pub mod externs;
pub mod pg_types;
pub mod sift_types;

pub use consts::*;
pub use pg_types::*;
pub use sift_types::*;
