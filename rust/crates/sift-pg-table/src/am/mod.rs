//! Table AM entrypoints, options, router, utility hooks, WAL decoding, vacuum helpers,
//! and visibility-map orphan/recycle FFI bindings.

pub mod am_entry;
pub mod am_leaf;
pub mod col_opts;
pub mod ops_upgrade;
pub mod opts_leaf;
pub mod opts_orch;
pub mod router;
pub mod util_leaf;
pub mod utility;
pub mod utility_ddl;
pub mod utility_pg;
pub mod vac_helpers;
pub mod vm_clear_orphan;
pub mod vm_recycle;
pub mod wal;
