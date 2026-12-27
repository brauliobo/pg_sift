use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
unsafe extern "C" {
    pub(super) fn sift_pg_maint_is_index(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_store_immutable_extents(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i_1: *mut i64,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_promote_next(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_0: *mut u64,
        u_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_merge_next(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i_2: i64,
        u_0: *mut u64,
        u_1: u64,
        u_2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_seal(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_worker_register(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i_1: i64,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_index_out(
        p_0: *mut c_void,
        u_0: *mut u64,
        u_2: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_dir_read(
        p_0: *mut c_void,
        p_1: *mut *mut c_void,
        p_2: *mut *mut c_void,
        i_1: *mut i64,
        i_2: *mut i64,
        u_0: *mut u64,
        u_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_lock_page(
        p_0: *mut c_void,
        i_1: i64,
        u_0: u64,
        u_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_claim(
        p_0: *mut c_void,
        u_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_progress_begin(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i_1: i64,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_rewrite_due(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_log_maint(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i_1: i64,
        i_2: i64,
        u_0: u64,
        u_1: u64,
        u_2: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_dir_part_replace(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i_1: i64,
        i_2: i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_switching(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        i_1: i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_dir_publish(
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        i_1: i64,
        i_2: i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_switched(
        p_0: *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_log_stall(
        p_0: *mut c_void,
        i_1: i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_worker_ok(
        p_0: *mut c_void,
        i_1: i64,
        i_2: i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_check_for_interrupts(err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_maint_meta_update(
        p_0: *mut c_void,
        i_1: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_worker_nap(i_1: i64, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_maint_sift_worker_step(
        p_0: *mut c_void,
        i_1: i64,
        u_1: *mut u64,
        u_2: u64,
        u_3: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_rel_missing(
        p_0: *mut *mut c_void,
        i_1: i64,
        i_2: i64,
        u_0: u64,
        u_1: u64,
        u_2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_refuse_partitioned_index(
        p_0: *mut c_void,
        u_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_set_locktag_advisory(
        i_1: i64,
        u_0: u64,
        u_1: u64,
        u_2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_quarantine_run(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i_1: i64,
        u_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_index_known_out(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i_1: i64,
        u_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_bulkdelete_tomb(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i_1: i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_dir_update(p_0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_maint_ereport(i_2: i64, u_1: u64, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_maint_mem_allocset_create(
        p_0: *mut c_void,
        p_1: *mut *mut c_void,
        p_2: *mut c_void,
        i_1: i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_relation_get_number_of_blocks(
        p_0: *mut c_void,
        u_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_mem_init_sub(
        p_0: *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_mem_assert_within(
        p_0: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_vacuum_seal(
        p_0: *mut c_void,
        p_2: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_vacuum_log(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        u_1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_sift_test_gate(
        p_0: *mut c_void,
        p_2: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_recycle(p_2: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_maint_vacuum_owes(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_vacuum_done(
        p_0: *mut c_void,
        p_2: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_maint_buffer_above_shrink(
        p_0: *mut c_void,
        p_2: *mut c_void,
        i_1: i64,
        u_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_vacuum_truncate(
        p_0: *mut c_void,
        p_2: *mut c_void,
        u_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_maint_space_rounds(
        p_2: *mut c_void,
        i_1: i64,
        u_1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_maint_space_budget(
        p_2: *mut c_void,
        i_1: i64,
        i_2: i64,
        u_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_maint_report_fallback(
        p_2: *mut c_void,
        i_1: i64,
        u_1: u64,
        u_2: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_test_wait(err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_maint_am_oid_is_derived(
        p_0: *mut c_void,
        i_1: i64,
        i_2: i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_elog(err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_maint_test_phase_wait(u_1: u64, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_maint_elog_2_5(i_1: i64, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_maint_test_maint_snapshot_gate(
        i_1: i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_elog_2_5_2(
        i_1: i64,
        u_1: u64,
        u_2: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_dsm_try(
        p_1: *mut c_void,
        u_0: *mut u64,
        u_1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_sift_backend_visit(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_mem_budget_bytes(
        i_1: i64,
        i_2: i64,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_horizon(
        p_0: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_u64from_full_transaction_id(
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_get_latest_snapshot(
        i_1: i64,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_relation_get_relid(
        p_0: *mut c_void,
        i_1: *mut i64,
        u_0: *mut u64,
        u_1: *mut u64,
        u_2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_cache_create_context(err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_maint_process_config_file(u_1: u64, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_maint_wait(i_1: i64, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_maint_shm_register_before_exit(
        i_1: i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_xact_callback(i_1: i64, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_maint_table_open(
        p_0: *mut *mut c_void,
        p_1: *mut *mut c_void,
        u_1: u64,
        u_2: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_vac_update_relstats(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_sift_damage_other_data(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i_1: i64,
        i_2: i64,
        u_0: u64,
        u_1: u64,
        u_2: u64,
        u_3: u64,
        u_4: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_wait_event(
        i_1: i64,
        u_0: u64,
        u_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_dsm_code_id(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        u_0: u64,
        u_1: u64,
        u_2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_pqsignal(i_1: i64, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_maint_shm_exit_after_connect(
        u_1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_shm_exit_after_connect_4_2(err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_maint_set_current_statement_start_timestamp(
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_maint_commit_transaction_command(err: *mut SiftErrBuf) -> SiftStatus;
}
