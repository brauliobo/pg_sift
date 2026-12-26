//! Consolidated Format 1 domain FFI modules.
//!
//! Strictly isolated from Format 2 (`f1 ⊥ f2`): zero `sift-f2-*` or `f2::*` imports.
//! Zero `longjmp` crosses a Rust stack frame.

#[cfg(feature = "host-pg")]
pub mod abi;
#[cfg(feature = "host-pg")]
pub mod amscan;
#[cfg(feature = "host-pg")]
pub mod build;
pub mod common;
pub mod compat;
#[cfg(feature = "host-pg")]
pub mod conn;
pub mod consts;
pub mod core;
pub mod dml;
#[cfg(feature = "host-pg")]
pub mod engine;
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
pub mod store_ops;
#[cfg(feature = "host-pg")]
pub mod tomb;
#[cfg(feature = "host-pg")]
pub mod track;
#[cfg(feature = "host-pg")]
pub mod wbuf;
