//! Consolidated Table Core C-ABI FFI subsystem: column API/dict/gorder/setsum,
//! row packing/state, Format 2 column-delta, 3-tier row locking, and table AM/WAL/VM.

#[cfg(feature = "host-pg")]
pub mod am;
#[cfg(feature = "host-pg")]
pub mod cd;
pub mod col;
pub mod common;
pub mod compat;
pub mod host_helpers;
#[cfg(feature = "host-pg")]
pub mod lock;
#[cfg(feature = "host-pg")]
pub mod row;
