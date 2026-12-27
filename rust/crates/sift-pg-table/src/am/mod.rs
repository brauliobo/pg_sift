//! Table AM entrypoints, options, router, utility hooks, WAL decoding, vacuum helpers,
//! and visibility-map orphan/recycle FFI bindings.

pub mod col_opts;
pub mod entry;
pub mod leaf;
pub mod ops_upgrade;
pub mod opts;
pub mod opts_orch;
pub mod router;
pub mod util;
pub mod utility;
pub mod utility_ddl;
pub mod utility_pg;
pub mod vac;
pub mod vm_clear_orphan;
pub mod vm_recycle;
pub mod wal;
