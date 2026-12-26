//! Consolidated Table C-ABI FFI subsystem: table AM, columnar AM glue, column API/dict/gorder,
//! row packing/state, Format 2 column-delta, 3-tier row locking, Format 2 table engines, and PG leaves.

#[cfg(feature = "host-pg")]
pub mod am;
#[cfg(feature = "host-pg")]
pub mod cd;
pub mod col;
#[cfg(feature = "host-pg")]
pub mod col_am;
pub mod col_delta_abi;
pub mod common;
pub mod compat;
#[cfg(feature = "host-pg")]
pub mod f2;
pub mod host_helpers;
#[cfg(feature = "host-pg")]
pub mod lock;
#[cfg(feature = "host-pg")]
pub mod pg_leaf;
#[cfg(feature = "host-pg")]
pub mod row;
