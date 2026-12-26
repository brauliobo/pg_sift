//! Core root runtime FFI cutover (`sys::crt`, `src/core/*.c` -> Rust).
//!
//! All fallible PostgreSQL host calls go through `SIFT_HOST_TRY`/`SIFT_HOST_CATCH`
//! C host hooks returning `SiftStatus` so `siglongjmp` never unwinds through Rust frames.

/// Returns a non-`Ok` `SiftStatus` from the enclosing function.
macro_rules! st_try {
    ($call:expr) => {
        match $call {
            sift_abi::SiftStatus::Ok => {}
            st => return st,
        }
    };
}
pub(crate) use st_try;

pub(crate) use crate::pg::externs::{
    sift_r3_host_check_interrupts, sift_r3_host_now_us, sift_r3_host_rel_name, sift_r3_host_rel_oid,
};
pub(crate) use crate::r3_f2_pc_ffi::pg_rs_call;
#[allow(unused_imports)]
pub use crate::sys::common::{
    BLCKSZ, CFullTransactionId, CLockRelId, CRelFileLocator, FIRST_NORMAL_TXID,
    INVALID_BLOCK_NUMBER, INVALID_OID, INVALID_TXID, MAX_BLOCK_NUMBER, copy_cstr, copy_cstr_u8,
    cstr_or_empty, fxid_is_valid, set_err, sift_fmix64, sift_fold64, txid_is_normal, txid_precedes,
};

pub mod cachebudget;
pub mod cachebudget_evict;
pub mod cachebudget_ops;
pub mod col_names_orch;
pub mod dispatch;
pub mod entry_pg_ops;
pub mod entry_pg_ops_ext;
pub mod errctx_extlock;
pub mod explain_json;
pub mod expr_eval;
pub mod expr_num;
pub mod expr_plan;
pub mod gen_sort;
pub mod horizon;
pub mod host;
pub mod host_cb;
pub mod manifest_combiner;
pub mod memcensus_limits;
pub mod memtrack;
pub mod memtrack_telemetry;
pub mod meta_peek;
pub mod misc;
pub mod morsel_test;
pub mod ops_inspect;
pub mod osa_order;
pub mod parbuild;
pub mod part_lock;
pub mod progress;
pub mod progress_ops;
pub mod progress_sql;
pub mod qual_contains;
pub mod qual_pipeline;
pub mod reader;
pub mod reads;
pub mod shred_host_ops;
pub mod small_pg;
pub mod sortruns;
pub mod src_fold;
pub mod test_harnesses;
#[cfg(feature = "testing")]
pub mod test_pg;
pub mod verify;
pub mod vexpr_ext;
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
