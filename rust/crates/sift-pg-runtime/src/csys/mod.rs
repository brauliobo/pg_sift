//! Core Subsystems (`par`, `shm`, `sql`, `store`, `visibility`) live
//! C-ABI cutover modules (`rust/crates/sift-ffi/src/r3_csys_ffi/`).
//!
//! All modules in this tree are gated behind `#[cfg(feature = "host-pg")]` and
//! Keep PostgreSQL `PG_TRY`/`siglongjmp` strictly on the C side of the FFI
//! Boundary via `SIFT_HOST_TRY` / `SIFT_RS_CALL`.

pub mod dsmreg_entry;
pub mod par_morsel;
pub mod par_pool;
pub mod shm_dsmreg;
pub mod sql_api;
pub mod sql_status;
pub mod store_ops;
pub mod store_qual;
pub mod vis;
pub mod vis_entry;
