//! `sift-pg-agg-exec`: vectorized aggregate execution, one module per domain.
//!
//! Calls into the rest of the extension go through [`host`], a table `sift-ffi` registers at load.

pub use sift_pg_base::{c_host, ffi_catch_or, ffi_guard, guard, try_status};

pub mod abi;
#[cfg(feature = "host-pg")]
pub mod batch;
#[cfg(feature = "host-pg")]
pub mod common;
pub mod compat;
pub mod consts;
#[cfg(feature = "host-pg")]
pub mod distinct;
pub mod f2;
pub mod filter;
#[cfg(feature = "host-pg")]
pub mod first;
#[cfg(feature = "host-pg")]
pub mod generic;
pub mod gpu;
pub mod group;
pub mod hash;
pub mod host;
#[cfg(feature = "host-pg")]
pub mod leaf;
#[cfg(feature = "host-pg")]
pub mod par;
pub mod pg;
#[cfg(feature = "host-pg")]
pub mod pipe;
#[cfg(feature = "host-pg")]
pub mod scan;
#[cfg(feature = "host-pg")]
pub mod spill;
#[cfg(feature = "host-pg")]
pub mod sweep;
#[cfg(feature = "host-pg")]
pub mod test;
#[cfg(feature = "host-pg")]
pub mod topn;
pub mod two;
#[cfg(feature = "host-pg")]
pub mod unnest;
pub mod vexpr;
pub mod win;

pub mod shared;

pub use abi::vec::*;
pub use compat::core::*;
