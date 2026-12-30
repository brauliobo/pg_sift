#![forbid(unsafe_code)]

//! Format-agnostic `sift_table` Table Access Method router, rewrite promotion
//! invariant, `ProcessUtility` planner/validator, logical-replication custom
//! RMGR `152`, and `fetch_price` cost helper (`src/table/`).

pub mod cache_util_engine;
pub mod chain_cache;
pub mod cost;
pub mod ddl_vac_engine;
pub mod f2_engines_abi_types;
pub mod dispatch;
pub mod f2_vac_orch;
pub mod gcache;
pub mod lock_ovf;
pub mod page_sample;
pub mod utility;
pub mod vac_order;
pub mod vac_runs_engine;
pub mod vm_plan;
pub mod vm_sweep;
pub mod wal;

pub use cost::{SIFT_TBL_COST_UNIT_US, clamp_row_est};
pub use dispatch::{CatalogForgetTarget, TableFormatMajor, catalog_forget_targets, new_file_major};
pub use utility::{DeferredDerivedQueue, resolve_rewrite_source};
pub use wal::{
    SIFT_TBL_CHANGE_HDR_SIZE, SIFT_TBL_LOG_MAX_BYTES, TblChangeHeader, TblWalOp,
    check_log_size_limit,
};
