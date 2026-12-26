//! Upward-free core runtime, root utilities, CRT leaves, SHM leaves and SIMD kernel tables.

pub mod common;
#[cfg(feature = "host-pg")]
pub mod crt;
pub mod hll;
pub mod root;
pub mod runtime;
pub mod shm;
pub mod simd;
