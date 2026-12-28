use crate::shm::maint::types;
use core::ffi::c_void;
unsafe extern "C" {
    #[link_name = "GetCurrentTimestamp"]
    pub(super) safe fn get_current_timestamp() -> u64;
    #[link_name = "sift_pg_maint_read_my_database_id"]
    pub(super) safe fn my_database_id() -> u64;
    #[link_name = "sift_pg_maint_read_my_proc_pid"]
    pub(super) safe fn my_proc_pid() -> u64;
    #[link_name = "sift_pg_maint_read_my_proc_number"]
    pub(super) safe fn my_proc_number() -> u64;
    #[link_name = "sift_pg_maint_read_my_backend_type"]
    pub(super) safe fn my_backend_type() -> u64;
    #[link_name = "RecoveryInProgress"]
    pub(super) safe fn recovery_in_progress() -> bool;
    #[link_name = "sift_pg_maint_read_is_under_postmaster"]
    pub(super) safe fn is_under_postmaster() -> u64;
    #[link_name = "IsInParallelMode"]
    pub(super) safe fn is_in_parallel_mode() -> bool;
    #[link_name = "sift_pg_maint_read_am_auto_vacuum_worker_process"]
    pub(super) safe fn am_auto_vacuum_worker_process() -> u64;
    #[link_name = "sift_pg_maint_read_active_snapshot_set"]
    pub(super) safe fn active_snapshot_set() -> u64;
    #[link_name = "sift_pg_maint_read_max_worker_processes"]
    pub(super) safe fn max_worker_processes() -> u64;
    #[link_name = "sift_pg_maint_read_max_wal_senders"]
    pub(super) safe fn max_wal_senders() -> u64;
    #[link_name = "sift_pg_maint_read_sync_rep_requested"]
    pub(super) safe fn sync_rep_requested() -> u64;
    #[link_name = "sift_pg_maint_read_xlog_standby_info_active"]
    pub(super) safe fn xlog_standby_info_active() -> u64;
    #[link_name = "sift_pg_maint_read_pg_wal_usage"]
    pub(super) safe fn pg_wal_usage() -> u64;
    #[link_name = "sift_pg_maint_read_data_directory"]
    pub(super) safe fn data_directory() -> *const core::ffi::c_char;
    #[link_name = "sift_pg_maint_read_config_reload_pending"]
    pub(super) safe fn config_reload_pending() -> u64;
    #[link_name = "sift_pg_maint_read_proc_exit_inprogress"]
    pub(super) safe fn proc_exit_inprogress() -> u64;
    #[link_name = "sift_pg_maint_read_my_beentry"]
    pub(super) safe fn my_beentry() -> u64;
    #[link_name = "sift_pg_maint_read_my_proc"]
    pub(super) safe fn my_proc() -> u64;
    #[link_name = "sift_pg_maint_read_max_backends"]
    pub(super) safe fn max_backends() -> u64;
    #[link_name = "GetCurrentSubTransactionId"]
    pub(super) safe fn get_current_sub_transaction_id() -> u32;
    #[link_name = "GetTopTransactionIdIfAny"]
    pub(super) safe fn get_top_transaction_id_if_any() -> u32;
    #[link_name = "sift_pg_maint_read_async_maintenance"]
    pub(super) safe fn async_maintenance() -> u64;
    #[link_name = "sift_pg_maint_read_maintenance_naptime"]
    pub(super) safe fn maintenance_naptime() -> u64;
    #[link_name = "sift_pg_maint_read_maintenance_cost_delay"]
    pub(super) safe fn maintenance_cost_delay() -> u64;
    #[link_name = "sift_pg_maint_read_maintenance_wal_rate"]
    pub(super) safe fn maintenance_wal_rate() -> u64;
    #[link_name = "sift_pg_maint_read_standby_conflicts"]
    pub(super) safe fn standby_conflicts() -> u64;
    #[link_name = "sift_pg_maint_read_vacuum_rewrite_limit"]
    pub(super) safe fn vacuum_rewrite_limit() -> u64;
    #[link_name = "sift_pg_maint_read_limit_or"]
    pub(super) safe fn limit_or() -> u64;
    #[link_name = "sift_pg_maint_read_limit"]
    pub(super) safe fn limit() -> u64;
    #[link_name = "sift_pg_maint_read_server_host"]
    pub(super) safe fn server_host() -> *const types::CMaintHost;
    #[link_name = "sift_pg_maint_read_max_derived_workers"]
    pub(super) safe fn max_derived_workers() -> u64;
    #[link_name = "sift_pg_maint_read_bgw_extra"]
    pub(super) safe fn bgw_extra() -> *const core::ffi::c_char;
    #[link_name = "sift_pg_maint_read_blcksz"]
    pub(super) safe fn blcksz() -> u64;
    #[link_name = "sift_pg_maint_read_get_xlog_insert_rec_ptr"]
    pub(super) safe fn get_xlog_insert_rec_ptr() -> u64;
    #[link_name = "sift_pg_maint_read_relation_get_relid"]
    pub(super) fn relation_get_relid(p0: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_index_relation_id"]
    pub(super) fn index_relation_id(p0: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_relation_persistence"]
    pub(super) fn relation_persistence(p0: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_relation_get_relation_name"]
    pub(super) fn relation_get_relation_name(p0: *const c_void) -> *const core::ffi::c_char;
    #[link_name = "sift_pg_maint_read_relation_access_method"]
    pub(super) fn relation_access_method(p0: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_get_top_transaction_id"]
    pub(super) safe fn get_top_transaction_id() -> u64;
    #[link_name = "sift_pg_maint_read_get_background_worker_type_by_pid"]
    pub(super) safe fn get_background_worker_type_by_pid(p0: i32) -> *const core::ffi::c_char;
    #[link_name = "sift_pg_maint_read_transaction_in_progress"]
    pub(super) safe fn transaction_in_progress(p0: u32) -> u64;
    #[link_name = "sift_pg_maint_read_transaction_aborted"]
    pub(super) safe fn transaction_aborted(p0: u32) -> u64;
    #[link_name = "sift_pg_maint_read_unlock_page"]
    pub(super) fn unlock_page(p0: *const c_void, p1: i32) -> u64;
    #[link_name = "sift_pg_maint_read_relation_needs_wal"]
    pub(super) fn relation_needs_wal(p0: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_find_option"]
    pub(super) safe fn find_option() -> u64;
    #[link_name = "sift_pg_maint_read_instr_time_set_current"]
    pub(super) safe fn instr_time_set_current() -> u64;
    #[link_name = "sift_pg_maint_read_sched_getaffinity"]
    pub(super) safe fn sched_getaffinity() -> u64;
    #[link_name = "sift_pg_maint_read_sched_setscheduler"]
    pub(super) safe fn sched_setscheduler() -> u64;
    #[link_name = "sift_pg_maint_read_proc_exit"]
    pub(super) safe fn proc_exit(p0: i32) -> u64;
    #[link_name = "sift_pg_maint_read_reset_latch"]
    pub(super) safe fn reset_latch() -> u64;
    #[link_name = "sift_pg_maint_read_kill"]
    pub(super) safe fn kill(p0: i32) -> u64;
    #[link_name = "sift_pg_maint_read_pgstat_begin_read_activity"]
    pub(super) fn pgstat_begin_read_activity(p0: i32, p1: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_spin_lock_acquire"]
    pub(super) fn spin_lock_acquire(p0: i32, p1: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_oid_is_valid"]
    pub(super) safe fn oid_is_valid(p0: u32, p1: u32) -> u64;
    #[link_name = "sift_pg_maint_read_pg_nargs"]
    pub(super) fn pg_nargs(p0: *const c_void, p1: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_sqlerrcode"]
    pub(super) fn sqlerrcode(p0: *const c_void, p1: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_strstr"]
    pub(super) fn strstr(p0: *const c_void, p1: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_resource_id"]
    pub(super) safe fn resource_id(p0: i32) -> u64;
    #[link_name = "sift_pg_maint_read_shm_lock"]
    pub(super) fn shm_lock(p0: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_shm_lock_shared"]
    pub(super) fn shm_lock_shared(p0: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_shm_unlock"]
    pub(super) fn shm_unlock(p0: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_shm_my_procno"]
    pub(super) safe fn shm_my_procno() -> u64;
    #[link_name = "sift_pg_maint_read_maint_options"]
    pub(super) fn maint_options(p0: *const c_void) -> *const super::CMaintOptions;
    #[link_name = "sift_pg_maint_read_u64set_probe"]
    pub(super) fn u64set_probe(p0: *const c_void, p1: u64) -> u64;
    #[link_name = "sift_pg_maint_read_test_watch"]
    pub(super) fn test_watch(p0: *const c_void, p1: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_maint_test_watch_attempt"]
    pub(super) fn maint_test_watch_attempt(p0: *const c_void, p1: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_maint_worker_by_pid"]
    pub(super) fn maint_worker_by_pid(p0: *const c_void, p1: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_pg_atomic_fetch_add_u64"]
    pub(super) fn pg_atomic_fetch_add_u64(p0: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_merge_locked"]
    pub(super) fn has_merge_callback(p0: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_isnull"]
    pub(super) fn isnull(p0: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_pid"]
    pub(super) fn pid(p0: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_tranche_new"]
    pub(super) fn tranche_new(p0: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_tranche_register"]
    pub(super) fn tranche_register(p0: i32, p1: *const c_void) -> u64;
}
