//! Core root runtime FFI cutover (`sys::crt`, `src/core/*.c` -> Rust).
//!
//! All fallible PostgreSQL host calls go through `SIFT_HOST_TRY`/`SIFT_HOST_CATCH`
//! C host hooks returning `SiftStatus` so `siglongjmp` never unwinds through Rust frames.

pub use crate::common::{
    BLCKSZ, CFullTransactionId, CLockRelId, CRelFileLocator, FIRST_NORMAL_TXID,
    INVALID_BLOCK_NUMBER, INVALID_OID, INVALID_TXID, MAX_BLOCK_NUMBER, copy_cstr, copy_cstr_u8,
    cstr_or_empty, fxid_is_valid, set_err, sift_fmix64, sift_fold64, txid_is_normal, txid_precedes,
};
pub(crate) use crate::pg::externs::{
    sift_r3_host_check_interrupts, sift_r3_host_now_us, sift_r3_host_rel_name, sift_r3_host_rel_oid,
};
pub(crate) use sift_pg_f2_storage::storage::common::pg_rs_call;

pub mod cachebudget;
pub mod cachebudget_evict;
pub mod cachebudget_ops;
pub use sift_pg_core::sys::crt::col_names_orch;
pub mod catalog_callbacks;
pub mod dispatch;
pub mod entry_pg_ops;
pub use catalog_callbacks as entry_pg_ops_ext;
pub mod errctx_extlock;
pub mod explain_json;
pub mod expr_eval;
pub mod expr_num;
pub mod expr_plan;
pub mod gen_sort;
pub mod horizon;
pub mod host;
pub use sift_pg_core::sys::crt::host_cb;
pub mod manifest_combiner;
pub mod memcensus_limits;
pub mod memtrack;
pub use sift_pg_core::sys::crt::memtrack_telemetry;
pub mod meta_peek;
pub use sift_pg_core::sys::crt::misc;
pub mod ops_inspect;
pub use sift_pg_core::sys::crt::osa_order;
pub mod parbuild;
pub mod part_lock;
pub mod progress;
pub mod progress_ops;
pub mod progress_sql;
pub use sift_pg_core::sys::crt::qual_contains;
pub use sift_pg_core::sys::crt::qual_pipeline;
pub mod reader;
pub mod reads;
pub use sift_pg_core::sys::crt::shred_host_ops;
pub mod small_pg;
pub mod sortruns;
pub mod src_fold;
pub use sift_pg_core::sys::crt::test_harnesses;
#[cfg(feature = "testing")]
pub mod test_pg;
pub mod vector_strings;
pub mod verify;
pub use vector_strings as vexpr_ext;
pub mod vis_dsm_ops;
pub mod worker;
pub mod writer;
pub mod xid_cache;

/// Phase visit IDs forwarded to C `sift_phase_visit(...)` under `SIFT_TESTING`.
#[repr(i32)]
#[derive(Clone, Copy, Debug)]
pub enum R3PhaseVisit {
    ReleaseGrant = 0,
    CacheTrackingSlot = 1,
    CacheReleaseContainerSlot = 2,
    CacheMarkChildren = 3,
    CacheResolvePendingResets = 4,
    CacheRegisterContainer = 5,
    CacheContainerLookup = 6,
    CacheContainerReserve = 7,
    CacheFindAnyTrackedEntry = 8,
    ProgressClaim = 9,
    ProgressSnapshot = 10,
    ProgressVisit = 11,
    ProgressPublish = 12,
    ProgressExit = 13,
    ProgressSubxact = 14,
    ProgressTransition = 15,
    ProgressBuildUnit = 16,
    ProgressEnter = 17,
    ProgressRecordValue = 18,
    ProgressFinish = 19,
    ProgressSqlLimitDefaults = 20,
    ProgressSqlResourceBounds = 21,
    ProgressSqlSampleRows = 22,
    ProgressSqlSum = 23,
    ProgressSqlReportRow = 24,
    ProgressSqlResourceUsage = 25,
    ProgressSqlExplain = 26,
    ProgressSqlRows = 27,
    OpsObjectAccess = 28,
}

pub(crate) use host::cache_prog::sift_r3_host_phase_visit;
pub(crate) use host::runtime::sift_r3_host_xact_touch;
