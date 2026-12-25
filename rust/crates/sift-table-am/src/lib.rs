#![forbid(unsafe_code)]

//! Format-agnostic `sift_table` Table Access Method router, rewrite promotion
//! invariant, `ProcessUtility` planner/validator, logical-replication custom
//! RMGR `152`, and `fetch_price` cost helper (`src/table/`).

pub mod cache_util_engine;
pub mod chain_cache;
pub mod cost;
pub mod ddl_vac_engine;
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

pub use cost::{
    IndexCostEstimate, SIFT_TBL_COST_UNIT_US, TableFetchModel, clamp_row_est,
    estimate_table_fetch_price, priced_index_cost,
};
pub use dispatch::{
    CatalogForgetTarget, F1_TABLE_OPTIONS, F2_TABLE_OPTIONS, SIFT_TBL_FORMAT1_MAJOR,
    SIFT_TBL_FORMAT2_MAJOR, TableAmCapabilities, TableAmRouter, TableFetchHandle, TableFormatMajor,
    TableFormatOps, TableFormatSource, TableOptionRow, TablePathsRow, TablePathsTriggerAction,
    TablePathsTriggerEvent, TableScanHandle, TableTarget, catalog_forget_targets, new_file_major,
    validate_table_option, validate_table_paths_trigger,
};
pub use utility::{
    AlterDepCheck, AlterTableCmdIr, CatalogIndexEntry, DdlHookTarget, DeferredDerivedQueue,
    ReindexObjectKind, RewriteState, TableRefIr, TierPolicyBinding, TierPolicyRebindAction,
    UtilityContext, UtilityPlan, UtilityStmtIr, apply_tier_policy_rebind, plan_tier_policy_rebind,
    plan_utility, resolve_rewrite_source,
};
pub use wal::{
    ReplicaIdentity, SIFT_TBL_CHANGE_HDR_SIZE, SIFT_TBL_LEGACY_RMGR_ID, SIFT_TBL_LEGACY_RMGR_NAME,
    SIFT_TBL_LOG_MAX_BYTES, SIFT_TBL_RMGR_ID, SIFT_TBL_RMGR_NAME, SIFT_TBL_WAL_FRAME_CRC,
    SIFT_TBL_WAL_FRAME_MAGIC, SIFT_TBL_WAL_FRAME_PREFIX, TblChangeHeader, TblChangeRecord,
    TblWalOp, ToastExpansionMeta, WalRelLocator, XLOG_SIFT_TBL_DELETE, XLOG_SIFT_TBL_INSERT,
    XLOG_SIFT_TBL_UPDATE, XLR_INFO_MASK, check_log_size_limit, check_publication_decode,
    describe_record, extract_old_key_attrs, is_supported_rmgr_id, should_emit_decoded_change,
};
