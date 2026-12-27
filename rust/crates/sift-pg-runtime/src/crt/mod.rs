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
pub mod entry;
pub mod small;
#[cfg(feature = "testing")]
pub mod test;
pub mod vis_dsm;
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
pub use sift_pg_core::sys::crt::{qual_contains, qual_pipeline};
pub mod reader;
pub mod reads;
pub use sift_pg_core::sys::crt::shred;
pub mod sortruns;
pub mod src_fold;
pub use sift_pg_core::sys::crt::test_harnesses;
pub mod vector_strings;
pub mod verify;
pub use vector_strings as vexpr_ext;
pub mod worker;
pub mod writer;
pub mod xid_cache;
#[repr(i32)]
#[derive(Clone, Copy, Debug)]
pub enum PhaseVisit {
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
#[unsafe(no_mangle)]
pub static sift_vtbl_runtime_crt: sift_pg_base::FnTable<65> = sift_pg_base::FnTable([
    catalog_callbacks::sift_cat_delete as *const ::core::ffi::c_void,
    catalog_callbacks::sift_cat_insert as *const ::core::ffi::c_void,
    catalog_callbacks::sift_cat_update as *const ::core::ffi::c_void,
    catalog_callbacks::sift_catalog_write_guard as *const ::core::ffi::c_void,
    catalog_callbacks::sift_change_owner as *const ::core::ffi::c_void,
    catalog_callbacks::sift_create_index as *const ::core::ffi::c_void,
    catalog_callbacks::sift_create_matview as *const ::core::ffi::c_void,
    catalog_callbacks::sift_create_trigger as *const ::core::ffi::c_void,
    catalog_callbacks::sift_depend as *const ::core::ffi::c_void,
    catalog_callbacks::sift_depend_expr as *const ::core::ffi::c_void,
    catalog_callbacks::sift_drop_object as *const ::core::ffi::c_void,
    catalog_callbacks::sift_index_set_state as *const ::core::ffi::c_void,
    catalog_callbacks::sift_maint_register_options as *const ::core::ffi::c_void,
    catalog_callbacks::sift_rel_label as *const ::core::ffi::c_void,
    catalog_callbacks::sift_relopt_alias_notice as *const ::core::ffi::c_void,
    catalog_callbacks::sift_relopt_removed_notice as *const ::core::ffi::c_void,
    catalog_callbacks::sift_undepend as *const ::core::ffi::c_void,
    errctx_extlock::sift_errctx_push_diagnostic as *const ::core::ffi::c_void,
    errctx_extlock::sift_extension_any_held as *const ::core::ffi::c_void,
    errctx_extlock::sift_extension_release as *const ::core::ffi::c_void,
    errctx_extlock::sift_extension_unlock as *const ::core::ffi::c_void,
    horizon::sift_horizon_read_unguard as *const ::core::ffi::c_void,
    horizon::sift_horizon_vacuum_read_end as *const ::core::ffi::c_void,
    horizon::sift_horizon_vacuum_read_end_lockrel as *const ::core::ffi::c_void,
    horizon::sift_standby_replay_floor as *const ::core::ffi::c_void,
    memtrack::sift_mem_init_slice as *const ::core::ffi::c_void,
    memtrack::sift_mem_maint_kb as *const ::core::ffi::c_void,
    memtrack::sift_mem_note_freed as *const ::core::ffi::c_void,
    memtrack::sift_mem_raw_bytes as *const ::core::ffi::c_void,
    memtrack::sift_mem_trim_os as *const ::core::ffi::c_void,
    memtrack::sift_mem_would_exceed as *const ::core::ffi::c_void,
    meta_peek::sift_meta_inspect_ops as *const ::core::ffi::c_void,
    meta_peek::sift_meta_quarantine_ops as *const ::core::ffi::c_void,
    meta_peek::sift_new_relation_format_minor as *const ::core::ffi::c_void,
    meta_peek::sift_tbl_pop_new_format as *const ::core::ffi::c_void,
    meta_peek::sift_tbl_push_new_format as *const ::core::ffi::c_void,
    ops_inspect::sift_log_maint as *const ::core::ffi::c_void,
    ops_inspect::sift_log_stall as *const ::core::ffi::c_void,
    parbuild::sift_par_barrier_join as *const ::core::ffi::c_void,
    parbuild::sift_par_divisor as *const ::core::ffi::c_void,
    part_lock::sift_part_lock_mode_held as *const ::core::ffi::c_void,
    part_lock::sift_part_lock_release as *const ::core::ffi::c_void,
    part_lock::sift_part_lock_stripe as *const ::core::ffi::c_void,
    part_lock::sift_part_shard_stripe as *const ::core::ffi::c_void,
    progress_ops::sift_progress_begin as *const ::core::ffi::c_void,
    progress_ops::sift_progress_build as *const ::core::ffi::c_void,
    progress_ops::sift_progress_build_end as *const ::core::ffi::c_void,
    progress_ops::sift_progress_end as *const ::core::ffi::c_void,
    progress_ops::sift_progress_enter as *const ::core::ffi::c_void,
    progress_ops::sift_progress_pass as *const ::core::ffi::c_void,
    progress_ops::sift_progress_phase as *const ::core::ffi::c_void,
    progress_ops::sift_progress_value as *const ::core::ffi::c_void,
    reads::sift_col_marks_paid as *const ::core::ffi::c_void,
    reads::sift_cwbuf_decoded as *const ::core::ffi::c_void,
    reads::sift_cwbuf_decoded_note as *const ::core::ffi::c_void,
    reads::sift_scans_note as *const ::core::ffi::c_void,
    reads::sift_scans_paid as *const ::core::ffi::c_void,
    worker::sift_job_name as *const ::core::ffi::c_void,
    worker::sift_worker_in_queue as *const ::core::ffi::c_void,
    worker::sift_worker_legacy_active as *const ::core::ffi::c_void,
    worker::sift_worker_nap as *const ::core::ffi::c_void,
    worker::sift_worker_paced as *const ::core::ffi::c_void,
    worker::sift_worker_queue_tier as *const ::core::ffi::c_void,
    xid_cache::sift_xid_cache_status as *const ::core::ffi::c_void,
    xid_cache::sift_xid_horizon_init as *const ::core::ffi::c_void,
]);
