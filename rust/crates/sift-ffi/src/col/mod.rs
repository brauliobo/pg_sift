//! Consolidated columnar C-ABI FFI subsystem: compression, shredding, AM, scope,
//! granules, Format 2 GPU/KLL/prefetch, tracking, drivers, and test harnesses.

#[cfg(feature = "host-pg")]
pub mod admin;
#[cfg(feature = "host-pg")]
pub mod am;
pub mod common;
pub mod compat;
pub mod compress;
#[cfg(feature = "host-pg")]
pub mod f2;
#[cfg(feature = "host-pg")]
pub mod fold_driver;
#[cfg(feature = "host-pg")]
pub mod gran;
#[cfg(feature = "host-pg")]
pub mod ks_host;
#[cfg(feature = "host-pg")]
pub mod ks_host_b;
#[cfg(feature = "host-pg")]
pub mod names_driver;
#[cfg(feature = "host-pg")]
pub mod names_host;
#[cfg(feature = "host-pg")]
pub mod pg_prim;
#[cfg(feature = "host-pg")]
pub mod scope;
pub mod shred;
#[cfg(feature = "host-pg")]
pub mod suggest_walk;
#[cfg(all(feature = "host-pg", feature = "testing"))]
pub mod test;
#[cfg(feature = "host-pg")]
pub mod track;
#[cfg(feature = "host-pg")]
pub mod types_host;
#[cfg(feature = "host-pg")]
pub mod types_host_b;
