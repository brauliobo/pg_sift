//! Shared-memory, maintenance, quarantine, and table/BM25 host FFI modules (`sys::shm`).
//!
//! Portable BM25 modules compile under both `host-pg` and `host-embed` (SQLite/MariaDB).
//! PostgreSQL-only modules (`core/maint`, `core/shm`, `core/quarantine`, `table/f2`, `col/am`)
//! are gated behind `#[cfg(feature = "host-pg")]`.

#[cfg(feature = "host-pg")]
pub mod agg_join;
#[cfg(feature = "host-pg")]
pub use sift_pg_core::sys::shm::col_track;
#[cfg(feature = "host-pg")]
pub mod combiner;
#[cfg(feature = "host-pg")]
pub mod dhash;
#[cfg(feature = "host-pg")]
pub mod lease;
pub mod maint;
#[cfg(feature = "host-pg")]
pub mod manifest_epoch;
#[cfg(feature = "host-pg")]
pub mod quar_qset;
#[cfg(feature = "host-pg")]
pub mod retired;
#[cfg(feature = "host-pg")]
pub mod tbl_fast_intent;
#[cfg(feature = "host-pg")]
pub mod tid;
#[cfg(feature = "host-pg")]
pub use sift_pg_core::sys::shm::tbl_vac_runs;
#[cfg(feature = "host-pg")]
pub mod tbl_vm_lease;
