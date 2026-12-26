//! Shared-memory, maintenance, quarantine, and table/BM25 host FFI modules (`sys::shm`).
//!
//! Portable BM25 modules compile under both `host-pg` and `host-embed` (SQLite/MariaDB).
//! PostgreSQL-only modules (`core/maint`, `core/shm`, `core/quarantine`, `table/f2`, `col/am`)
//! are gated behind `#[cfg(feature = "host-pg")]`.

pub use sift_pg_core::sys::shm::bm25_eval_par;
pub use sift_pg_core::sys::shm::bm25_runs;

#[cfg(feature = "host-pg")]
pub mod agg_join;
#[cfg(feature = "host-pg")]
pub use sift_pg_core::sys::shm::bm25_pg_rest;
#[cfg(feature = "host-pg")]
pub use sift_pg_core::sys::shm::col_am_rest;
#[cfg(feature = "host-pg")]
pub mod maint_claim;
#[cfg(feature = "host-pg")]
pub mod maint_db;
#[cfg(feature = "host-pg")]
pub mod maint_jobs;
#[cfg(feature = "host-pg")]
pub mod maint_kick;
#[cfg(feature = "host-pg")]
pub mod maint_sched;
#[cfg(feature = "host-pg")]
pub mod maint_snapshot;
#[cfg(feature = "host-pg")]
pub mod maint_types;
#[cfg(feature = "host-pg")]
pub mod quar_qset;
#[cfg(feature = "host-pg")]
pub mod shm_combiner;
#[cfg(feature = "host-pg")]
pub mod shm_dhash;
#[cfg(feature = "host-pg")]
pub mod shm_lease;
#[cfg(feature = "host-pg")]
pub mod shm_manifest_epoch;
#[cfg(feature = "host-pg")]
pub mod shm_retired;
#[cfg(feature = "host-pg")]
pub mod shm_tid;
#[cfg(feature = "host-pg")]
pub mod tbl_fast_intent;
#[cfg(feature = "host-pg")]
pub use sift_pg_core::sys::shm::tbl_vac_runs;
#[cfg(feature = "host-pg")]
pub mod tbl_vm_lease;
