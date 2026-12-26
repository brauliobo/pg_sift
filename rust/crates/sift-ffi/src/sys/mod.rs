//! Consolidated core runtime, root utilities, CRT, core subsystems, maintenance, SHM, and SIMD FFI (`sys`).

pub use sift_pg_core::sys::common;
pub mod compat;
#[cfg(feature = "host-pg")]
#[cfg_attr(not(feature = "testing"), allow(dead_code, unused_imports))]
pub mod crt;
#[cfg(feature = "host-pg")]
#[cfg_attr(not(feature = "testing"), allow(dead_code, unused_imports))]
pub mod csys;
pub use sift_pg_core::sys::hll;
#[cfg(feature = "host-pg")]
#[cfg_attr(not(feature = "testing"), allow(dead_code, unused_imports))]
pub mod maint;
pub mod root;
#[cfg_attr(not(feature = "host-pg"), allow(dead_code))]
pub mod runtime;
pub mod shm;
pub mod simd;
