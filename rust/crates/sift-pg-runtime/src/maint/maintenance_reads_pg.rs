use core::ffi::c_void;
unsafe extern "C" {
    #[link_name = "GetCurrentTimestamp"]
    fn sift_pg_maint_read_get_current_timestamp() -> u64;
    fn sift_pg_maint_read_my_database_id() -> u64;
    fn sift_pg_maint_read_my_proc_pid() -> u64;
    fn sift_pg_maint_read_my_proc_number() -> u64;
    fn sift_pg_maint_read_my_backend_type() -> u64;
    #[link_name = "RecoveryInProgress"]
    fn sift_pg_maint_read_recovery_in_progress() -> bool;
    fn sift_pg_maint_read_is_under_postmaster() -> u64;
    #[link_name = "IsInParallelMode"]
    fn sift_pg_maint_read_is_in_parallel_mode() -> bool;
    #[link_name = "sift_pg_is_parallel_worker_u64"]
    fn sift_pg_maint_read_is_parallel_worker() -> u64;
    fn sift_pg_maint_read_am_auto_vacuum_worker_process() -> u64;
    fn sift_pg_maint_read_active_snapshot_set() -> u64;
    fn sift_pg_maint_read_max_worker_processes() -> u64;
    fn sift_pg_maint_read_max_wal_senders() -> u64;
    fn sift_pg_maint_read_sync_rep_requested() -> u64;
    fn sift_pg_maint_read_xlog_standby_info_active() -> u64;
    fn sift_pg_maint_read_pg_wal_usage() -> u64;
    fn sift_pg_maint_read_uintptr_t() -> u64;
    fn sift_pg_maint_read_config_reload_pending() -> u64;
    fn sift_pg_maint_read_proc_exit_inprogress() -> u64;
    fn sift_pg_maint_read_my_beentry() -> u64;
    fn sift_pg_maint_read_my_proc() -> u64;
    fn sift_pg_maint_read_max_backends() -> u64;
    #[link_name = "GetCurrentSubTransactionId"]
    fn sift_pg_maint_read_get_current_sub_transaction_id() -> u32;
    #[link_name = "GetTopTransactionIdIfAny"]
    fn sift_pg_maint_read_get_top_transaction_id_if_any() -> u32;
    fn sift_pg_maint_read_async_maintenance() -> u64;
    fn sift_pg_maint_read_maintenance_naptime() -> u64;
    fn sift_pg_maint_read_maintenance_cost_delay() -> u64;
    fn sift_pg_maint_read_maintenance_wal_rate() -> u64;
    fn sift_pg_maint_read_standby_conflicts() -> u64;
    fn sift_pg_maint_read_vacuum_rewrite_limit() -> u64;
    fn sift_pg_maint_read_limit_or() -> u64;
    fn sift_pg_maint_read_limit() -> u64;
    fn sift_pg_maint_read_uintptr_t_2_8() -> u64;
    fn sift_pg_maint_read_pg_cache_line_size() -> u64;
    fn sift_pg_maint_read_max_derived_workers() -> u64;
    fn sift_pg_maint_read_bgw_extra() -> u64;
    fn sift_pg_maint_read_blcksz() -> u64;
    fn sift_pg_maint_read_get_xlog_insert_rec_ptr() -> u64;
    fn sift_pg_maint_read_relation_get_relid(p0: *const c_void) -> u64;
    fn sift_pg_maint_read_rd_index(p0: *const c_void) -> u64;
    fn sift_pg_maint_read_rd_rel(p0: *const c_void) -> u64;
    fn sift_pg_maint_read_relation_get_relation_name(p0: *const c_void) -> u64;
    fn sift_pg_maint_read_rd_rel_2_18(p0: *const c_void) -> u64;
    fn sift_pg_maint_read_get_top_transaction_id() -> u64;
    fn sift_pg_maint_read_get_background_worker_type_by_pid(p0: *const c_void) -> u64;
    fn sift_pg_maint_read_transaction_id_is_valid(p0: *const c_void) -> u64;
    fn sift_pg_maint_read_transaction_id_is_valid_2_22(p0: *const c_void) -> u64;
    fn sift_pg_maint_read_unlock_page(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_maint_read_relation_needs_wal(p0: *const c_void) -> u64;
    fn sift_pg_maint_read_find_option() -> u64;
    fn sift_pg_maint_read_instr_time_set_current() -> u64;
    fn sift_pg_maint_read_sched_getaffinity() -> u64;
    fn sift_pg_maint_read_sched_setscheduler() -> u64;
    fn sift_pg_maint_read_proc_exit(p0: *const c_void) -> u64;
    fn sift_pg_maint_read_reset_latch() -> u64;
    fn sift_pg_maint_read_kill(p0: *const c_void) -> u64;
    fn sift_pg_maint_read_pgstat_begin_read_activity(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_maint_read_spin_lock_acquire(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_maint_read_oid_is_valid(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_maint_read_pg_nargs(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_maint_read_sqlerrcode(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_maint_read_strstr(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_maint_read_resource_id(p0: *const c_void) -> u64;
    fn sift_pg_maint_read_uintptr_t_4_0() -> u64;
    fn sift_pg_maint_read_uintptr_t_4_1() -> u64;
    fn sift_pg_maint_read_shm_lock(p0: *const c_void) -> u64;
    fn sift_pg_maint_read_shm_lock_shared(p0: *const c_void) -> u64;
    fn sift_pg_maint_read_shm_unlock(p0: *const c_void) -> u64;
    fn sift_pg_maint_read_shm_my_procno() -> u64;
    fn sift_pg_maint_read_maint_options(p0: *const c_void) -> u64;
    fn sift_pg_maint_read_u64set_probe(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_maint_read_test_watch(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_maint_read_maint_test_watch_attempt(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_maint_read_maint_worker_by_pid(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_maint_read_pg_atomic_fetch_add_u64(p0: *const c_void) -> u64;
    fn sift_pg_maint_read_merge_locked(p0: *const c_void) -> u64;
    fn sift_pg_maint_read_isnull(p0: *const c_void) -> u64;
    fn sift_pg_maint_read_pid(p0: *const c_void) -> u64;
    fn sift_pg_maint_read_tranche_new(p0: *const c_void) -> u64;
    fn sift_pg_maint_read_tranche_register(p0: *const c_void, p1: *const c_void) -> u64;
}
#[inline]
pub(super) unsafe fn invoke(op: u32, p0: *const c_void, p1: *const c_void, i0: i64) -> u64 {
    // SAFETY: each host call borrows only the indicated fields for its duration.
    unsafe {
        match op {
            1 => match i0 {
                0 => sift_pg_maint_read_get_current_timestamp(),
                1 => sift_pg_maint_read_my_database_id(),
                2 => sift_pg_maint_read_my_proc_pid(),
                3 => sift_pg_maint_read_my_proc_number(),
                4 => sift_pg_maint_read_my_backend_type(),
                5 => u64::from(sift_pg_maint_read_recovery_in_progress()),
                6 => sift_pg_maint_read_is_under_postmaster(),
                7 => u64::from(sift_pg_maint_read_is_in_parallel_mode()),
                8 => sift_pg_maint_read_is_parallel_worker(),
                9 => sift_pg_maint_read_am_auto_vacuum_worker_process(),
                10 => sift_pg_maint_read_active_snapshot_set(),
                11 => sift_pg_maint_read_max_worker_processes(),
                12 => sift_pg_maint_read_max_wal_senders(),
                13 => sift_pg_maint_read_sync_rep_requested(),
                14 => sift_pg_maint_read_xlog_standby_info_active(),
                15 => sift_pg_maint_read_pg_wal_usage(),
                16 => sift_pg_maint_read_uintptr_t(),
                17 => sift_pg_maint_read_config_reload_pending(),
                18 => sift_pg_maint_read_proc_exit_inprogress(),
                19 => sift_pg_maint_read_my_beentry(),
                20 => sift_pg_maint_read_my_proc(),
                21 => sift_pg_maint_read_max_backends(),
                22 => u64::from(sift_pg_maint_read_get_current_sub_transaction_id()),
                _ => u64::from(sift_pg_maint_read_get_top_transaction_id_if_any()),
            },
            2 => match i0 {
                0 => sift_pg_maint_read_async_maintenance(),
                1 => sift_pg_maint_read_maintenance_naptime(),
                2 => sift_pg_maint_read_maintenance_cost_delay(),
                3 => sift_pg_maint_read_maintenance_wal_rate(),
                4 => sift_pg_maint_read_standby_conflicts(),
                5 => sift_pg_maint_read_vacuum_rewrite_limit(),
                6 => sift_pg_maint_read_limit_or(),
                7 => sift_pg_maint_read_limit(),
                8 => sift_pg_maint_read_uintptr_t_2_8(),
                9 => sift_pg_maint_read_pg_cache_line_size(),
                10 => sift_pg_maint_read_max_derived_workers(),
                11 => sift_pg_maint_read_bgw_extra(),
                12 => sift_pg_maint_read_blcksz(),
                13 => sift_pg_maint_read_get_xlog_insert_rec_ptr(),
                14 => sift_pg_maint_read_relation_get_relid(p0),
                15 => sift_pg_maint_read_rd_index(p0),
                16 => sift_pg_maint_read_rd_rel(p0),
                17 => sift_pg_maint_read_relation_get_relation_name(p0),
                18 => sift_pg_maint_read_rd_rel_2_18(p0),
                19 => sift_pg_maint_read_get_top_transaction_id(),
                20 => sift_pg_maint_read_get_background_worker_type_by_pid(p0),
                21 => sift_pg_maint_read_transaction_id_is_valid(p0),
                _ => sift_pg_maint_read_transaction_id_is_valid_2_22(p0),
            },
            3 => match i0 {
                0 => sift_pg_maint_read_unlock_page(p0, p1),
                1 => sift_pg_maint_read_relation_needs_wal(p0),
                2 => sift_pg_maint_read_find_option(),
                3 => sift_pg_maint_read_instr_time_set_current(),
                4 => sift_pg_maint_read_sched_getaffinity(),
                5 => sift_pg_maint_read_sched_setscheduler(),
                6 => sift_pg_maint_read_proc_exit(p0),
                7 => sift_pg_maint_read_reset_latch(),
                8 => sift_pg_maint_read_kill(p0),
                9 => sift_pg_maint_read_pgstat_begin_read_activity(p0, p1),
                10 => sift_pg_maint_read_spin_lock_acquire(p0, p1),
                11 => sift_pg_maint_read_oid_is_valid(p0, p1),
                12 => sift_pg_maint_read_pg_nargs(p0, p1),
                13 => sift_pg_maint_read_sqlerrcode(p0, p1),
                14 => sift_pg_maint_read_strstr(p0, p1),
                _ => sift_pg_maint_read_resource_id(p0),
            },
            4 => match i0 {
                0 => sift_pg_maint_read_uintptr_t_4_0(),
                1 => sift_pg_maint_read_uintptr_t_4_1(),
                2 => sift_pg_maint_read_shm_lock(p0),
                3 => sift_pg_maint_read_shm_lock_shared(p0),
                4 => sift_pg_maint_read_shm_unlock(p0),
                5 => sift_pg_maint_read_shm_my_procno(),
                6 => sift_pg_maint_read_maint_options(p0),
                7 => sift_pg_maint_read_u64set_probe(p0, p1),
                8 => sift_pg_maint_read_test_watch(p0, p1),
                9 => sift_pg_maint_read_maint_test_watch_attempt(p0, p1),
                10 => sift_pg_maint_read_maint_worker_by_pid(p0, p1),
                11 => sift_pg_maint_read_pg_atomic_fetch_add_u64(p0),
                12 => sift_pg_maint_read_merge_locked(p0),
                13 => sift_pg_maint_read_isnull(p0),
                14 => sift_pg_maint_read_pid(p0),
                15 => sift_pg_maint_read_tranche_new(p0),
                _ => sift_pg_maint_read_tranche_register(p0, p1),
            },
            _ => 0,
        }
    }
}
