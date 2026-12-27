//! `sift-pg-base`: the PostgreSQL C-ABI foundation shared by the `sift-pg-*` crates.
//!
//! - [`abi`]: PostgreSQL and Sift `#[repr(C)]` mirrors and constants.
//! - [`pg`]: server leaf declarations, `MemoryContext` helpers and `SIFT_HOST_TRY` wrappers.
//! - [`guard`]: keeps panics from unwinding across `extern "C"`; home of [`ffi_guard!`] and [`try_status!`].
//! - [`cpu`]: the SIMD dispatch registry the kernel tables rebind from.
//! - [`c_host`]: the `sift_host_*` adapter implementing `sift_host::Host`.

pub use sift_pg_sys as sys;

pub mod abi;
pub mod c_host;
pub mod cpu;
pub mod frame;
pub mod guard;
mod host_table;
mod leaf_calls;
pub mod pg;
