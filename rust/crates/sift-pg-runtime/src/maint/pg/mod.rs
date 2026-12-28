use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg_request;
pub(crate) trait Request {
    unsafe fn call(&mut self, err: *mut SiftErrBuf) -> SiftStatus;
    fn execute(&mut self) -> Result<(), SiftError> {
        unsafe { sift_pg_base::host_result!(self.call()) }
    }
}
pg_request!(AmOidIsDerived, sift_pg_maint_am_oid_is_derived, in arg0: *mut sift_abi::HostRel, in number1: i64, in number2: i64);
pg_request!(ApiAmByOid, sift_pg_maint_api_am_by_oid, out number1: i64, out value0: u64, in value1: u64, in value2: u64);
pg_request!(ApiCheckDesc, sift_pg_maint_api_check_desc, in arg0: *mut u8, in arg1: *mut u8, in number1: i64, in number2: i64);
pg_request!(ApiCheckDesc52, sift_pg_maint_api_check_desc_5_2, in arg0: *mut u8, in arg1: *mut u8, in arg2: *mut core::ffi::c_char, in number1: i64, out value0: u64, in value1: u64, in value2: u64);
pg_request!(BulkdeleteTomb, sift_pg_maint_bulkdelete_tomb, in arg0: *mut u8, in arg1: *mut u8, in number1: i64);
pg_request!(CacheCreateContext, sift_pg_maint_cache_create_context);
pg_request!(CastNode, sift_pg_maint_cast_node, in arg0: *mut u8, out value1: u64, out value2: u64);
pg_request!(CheckForInterrupts, sift_pg_check_interrupts);
pg_request!(Claim, sift_pg_maint_claim, in arg0: *mut u8, in value0: u64);
pg_request!(CommitTransactionCommand, sift_pg_commit_transaction);
pg_request!(CstringToText, sift_pg_maint_cstring_to_text, in arg0: *mut u8, out value0: u64);
pg_request!(DerivedReclaim, sift_pg_maint_derived_reclaim, in arg0: *mut u8, in arg1: *mut u8, out value1: u64);
pg_request!(DerivedStep, sift_pg_maint_derived_step, out value1: u64, in value2: u64);
pg_request!(DirPartReplace, sift_pg_maint_dir_part_replace, in arg0: *mut u8, in arg1: *mut u8, in number1: i64, in number2: i64);
pg_request!(DirPublish, sift_pg_maint_dir_publish, in arg1: *mut u8, in arg2: *mut u8, in arg3: *mut u8, in arg4: *mut u8, in number1: i64, in number2: i64);
pg_request!(DirRead, sift_pg_maint_dir_read, in arg0: *mut u8, out arg1: *mut u8, out arg2: *mut u8, out number1: i64, out number2: i64, out value0: u64, out value1: u64);
pg_request!(DirUpdate, sift_pg_maint_dir_update, in arg0: *mut u8);
pg_request!(DsmCodeId, sift_pg_maint_dsm_code_id, in arg0: *mut core::ffi::c_char, in arg1: *mut core::ffi::c_char, in arg2: *mut core::ffi::c_char, in arg3: *mut u8, in value0: u64, in value1: u64, out value2: u64);
pg_request!(DsmTry, sift_pg_maint_dsm_try, in arg1: *mut u8, out value0: u64, in value1: u64);
pg_request!(Elog, sift_pg_maint_elog);
pg_request!(Elog25, sift_pg_maint_elog_2_5, in number1: i64);
pg_request!(Elog252, sift_pg_maint_elog_2_5_2, in number1: i64, in value1: u64, in value2: u64);
pg_request!(Ereport, sift_pg_maint_ereport, in number2: i64, in value1: u64);
pg_request!(GetLatestSnapshot, sift_pg_maint_get_latest_snapshot, in number1: i64, out value0: u64);
pg_request!(GucMalloc, sift_pg_maint_guc_malloc, out value1: u64, in value2: u64);
pg_request!(Horizon, sift_pg_maint_horizon, in arg0: *mut u8, out value0: u64);
#[derive(Default)]
pub(crate) struct IndexClose {
    pub(crate) arg0: *mut u8,
    pub(crate) number1: i64,
}
impl Request for IndexClose {
    unsafe fn call(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        unsafe {
            sift_pg_base::pg::externs::sift_pg_index_close(
                self.arg0.cast(),
                self.number1 as i32,
                err,
            )
        }
    }
}
pg_request!(IndexGetRelation, sift_pg_maint_index_get_relation, in number1: i64, in value1: u64, out value2: u64, out value3: u64);
pg_request!(IndexKnownOut, sift_pg_maint_index_known_out, in arg0: *mut u8, in arg1: *mut u8, in number1: i64, out value1: u64);
pg_request!(IndexOut, sift_pg_maint_index_out, in arg0: *mut u8, out value0: u64, in value2: u64);
pg_request!(IsIndex, sift_pg_maint_is_index, in arg0: *mut u8, in arg1: *mut u8, out value0: u64);
pg_request!(LockPage, sift_pg_maint_lock_page, in arg0: *mut u8, in number1: i64, in value0: u64, out value1: u64);
pg_request!(LogMaint, sift_pg_maint_log_maint, in arg0: *mut u8, in arg1: *mut core::ffi::c_char, in number1: i64, in number2: i64, in value0: u64, in value1: u64, in value2: u64);
pg_request!(LogStall, sift_pg_maint_log_stall, in arg0: *mut u8, in number1: i64);
pg_request!(MaintBufferAboveShrink, sift_pg_maint_maint_buffer_above_shrink, in arg0: *mut u8, in arg2: *mut u8, in number1: i64, out value1: u64);
pg_request!(MaintReportFallback, sift_pg_maint_maint_report_fallback, in arg2: *mut u8, in number1: i64, in value1: u64, in value2: u64);
pg_request!(MaintRescanDatabase, sift_pg_maint_maint_rescan_database, in arg0: *mut u8);
pg_request!(MaintRun, sift_pg_maint_maint_run, in arg0: *mut u8, in arg1: *mut u8, out number1: i64, in value1: u64);
pg_request!(MaintSpaceBudget, sift_pg_maint_maint_space_budget, in arg2: *mut u8, in number1: i64, in number2: i64, out value1: u64);
pg_request!(MaintSpaceRounds, sift_pg_maint_maint_space_rounds, in arg2: *mut u8, in number1: i64, in value1: u64);
pg_request!(MaintStepFailed, sift_pg_maint_maint_step_failed, in arg0: *mut u8, in arg1: *mut u8, in number1: i64);
pg_request!(MaintStorageFailed, sift_pg_maint_maint_storage_failed, in arg0: *mut u8, in arg1: *mut u8);
pg_request!(MaintStorageStep, sift_pg_maint_maint_storage_step, in arg0: *mut u8, in arg1: *mut u8, out value1: u64);
pg_request!(MaintWakeHere, sift_pg_maint_maint_wake_here, in arg0: *mut u8, in number1: i64, in value1: u64, in value2: u64, in value3: u64, in value4: u64);
pg_request!(MaintainF2, sift_pg_maint_maintain_f2, in arg0: *mut u8, out number1: i64, out number2: i64, out value1: u64, in value2: u64, in value3: u64);
pg_request!(MayInspectRel, sift_pg_maint_may_inspect_rel, out value0: u64, in value1: u64, in value2: u64);
pg_request!(MemAllocsetCreate, sift_pg_maint_mem_allocset_create, in arg0: *mut u8, out arg1: *mut u8, in arg2: *mut u8, in number1: i64);
pg_request!(MemAssertWithin, sift_pg_maint_mem_assert_within, in arg0: *mut u8);
pg_request!(MemBudgetBytes, sift_pg_maint_mem_budget_bytes, in number1: i64, in number2: i64, out value0: u64);
pg_request!(MemInitSub, sift_pg_maint_mem_init_sub, in arg0: *mut u8, in arg1: *mut u8);
pg_request!(MergeLocked, sift_pg_maint_merge_locked, in arg0: *mut u8, in arg1: *mut u8, out value1: u64, in value2: u64);
pg_request!(MergeNext, sift_pg_maint_merge_next, in arg0: *mut u8, in arg1: *mut u8, in number2: i64, out value0: u64, in value1: u64, out value2: u64);
pg_request!(MetaPeekFormat, sift_pg_maint_meta_peek_format, in arg0: *mut u8, out value1: u64);
pg_request!(MetaUpdate, sift_pg_maint_meta_update, in arg0: *mut u8, out number1: i64);
pg_request!(PopActiveSnapshot, sift_pg_pop_active_snapshot);
pg_request!(Pqsignal, sift_pg_maint_pqsignal, in number1: i64);
pg_request!(PrevUtility, sift_pg_maint_prev_utility, in arg0: *mut u8);
pg_request!(PrevUtility43, sift_pg_maint_prev_utility_4_3);
pg_request!(ProcessConfigFile, sift_pg_maint_process_config_file, in value1: u64);
pg_request!(ProgressBegin, sift_pg_maint_progress_begin, in arg0: *mut u8, in arg1: *mut u8, in number1: i64, out value0: u64);
pg_request!(PromoteNext, sift_pg_maint_promote_next, in arg0: *mut u8, in arg1: *mut u8, out value0: u64, out value1: u64);
pg_request!(Pstrdup, sift_pg_maint_pstrdup, in arg0: *mut u8, out value0: u64);
pg_request!(PushActiveSnapshot, sift_pg_maint_push_active_snapshot);
pg_request!(QuarantineRun, sift_pg_maint_quarantine_run, in arg0: *mut u8, in arg1: *mut u8, in number1: i64, out value1: u64);
pg_request!(Recycle, sift_pg_maint_recycle, in arg2: *mut u8);
pg_request!(RefusePartitionedIndex, sift_pg_maint_refuse_partitioned_index, in arg0: *mut u8, in value0: u64);
pg_request!(RelMissing, sift_pg_maint_rel_missing, out arg0: *mut u8, in number1: i64, in number2: i64, in value0: u64, in value1: u64, out value2: u64);
pg_request!(RelMustExist, sift_pg_maint_rel_must_exist, out value1: u64, in value2: u64);
#[derive(Default)]
pub(crate) struct RelationClose {
    pub(crate) arg0: *mut u8,
    pub(crate) number1: i64,
}
impl Request for RelationClose {
    unsafe fn call(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        unsafe {
            sift_pg_base::pg::externs::sift_pg_relation_close(
                self.arg0.cast(),
                self.number1 as i32,
                err,
            )
        }
    }
}
pg_request!(RelationGetNumberOfBlocks, sift_pg_rel_nblocks, in arg0: *mut u8, out value1: u32);
pg_request!(RelationGetRelid, sift_pg_maint_relation_get_relid, in arg0: *mut sift_abi::HostRel, out number1: i64, out value0: u64, out value1: u64, out value2: u64);
pg_request!(RequireWritable, sift_pg_maint_require_writable, in arg0: *mut u8);
pg_request!(ResultRow, sift_pg_maint_result_row, in arg0: *mut u8, in arg1: *mut u8, in arg2: *mut u8, out value0: u64);
pg_request!(RewriteDue, sift_pg_maint_rewrite_due, in arg0: *mut u8, in arg1: *mut u8, out arg2: *mut u8, out value0: u64);
pg_request!(RsMaintVaccleanupBodyCb, sift_pg_maint_rs_maint_vaccleanup_body_cb, in arg0: *mut u8, in arg1: *mut u8, in number1: i64, in number2: i64, in value1: u64);
pg_request!(Seal, sift_pg_maint_seal, in arg0: *mut u8, in arg1: *mut u8, out value0: u64);
pg_request!(
    SetCurrentStatementStartTimestamp,
    sift_pg_maint_set_current_statement_start_timestamp
);
pg_request!(SetLocktagAdvisory, sift_pg_maint_set_locktag_advisory, in number1: i64, in value0: u64, in value1: u64, out value2: u64);
pg_request!(ShmExitAfterConnect, sift_pg_maint_shm_exit_after_connect, in value1: u64);
pg_request!(
    ShmExitAfterConnect42,
    sift_pg_maint_shm_exit_after_connect_4_2
);
pg_request!(ShmRegisterBeforeExit, sift_pg_maint_shm_register_before_exit, in number1: i64);
pg_request!(SiftDamageOtherData, sift_pg_maint_sift_damage_other_data, in arg0: *mut core::ffi::c_char, in arg1: *mut core::ffi::c_char, in number1: i64, in number2: i64, in value0: u64, in value1: u64, in value2: u64, in value3: u64, in value4: u64);
pg_request!(SiftMaintStepFn, sift_pg_maint_sift_maint_step_fn, in arg0: *mut u8, in arg1: *mut u8, in arg2: *mut u8, out value1: u64);
pg_request!(SiftPacerTier, sift_pg_maint_sift_pacer_tier, in arg0: *mut u8, in number1: i64);
pg_request!(SiftTestGate, sift_pg_maint_sift_test_gate, in arg0: *mut u8, in arg2: *mut u8);
pg_request!(SiftWorkerStep, sift_pg_maint_sift_worker_step, in arg0: *mut u8, in number1: i64, out value1: u64, in value2: u64, in value3: u64);
pg_request!(StoreImmutableExtents, sift_pg_maint_store_immutable_extents, in arg0: *mut u8, in arg1: *mut u8, out number1: i64, out value0: u64);
pg_request!(Strcmp, sift_pg_maint_strcmp, out value1: u64);
pg_request!(Switched, sift_pg_maint_switched, in arg0: *mut u8, in arg1: *mut u8);
pg_request!(Switching, sift_pg_maint_switching, in arg0: *mut u8, in arg1: *mut u8, in arg2: *mut u8, in number1: i64);
pg_request!(TableOpen, sift_pg_maint_table_open, out arg0: *mut u8, out arg1: *mut u8, in value1: u64, in value2: u64);
pg_request!(TestMaintSnapshotGate, sift_pg_maint_test_maint_snapshot_gate, in number1: i64);
pg_request!(TestPhaseWait, sift_pg_maint_test_phase_wait, in value1: u64);
pg_request!(TestWait, sift_pg_maint_test_wait);
pg_request!(TryRelationOpen, sift_pg_maint_try_relation_open, out value1: u64, in value2: u64);
pg_request!(TuplestorePutvalues, sift_pg_maint_tuplestore_putvalues, in arg0: *mut u8, in arg1: *mut u8, in arg2: *mut u8);
pg_request!(U64FromFullTransactionId, sift_pg_maint_u64from_full_transaction_id, out value0: u64);
pg_request!(UnpackSqlState, sift_pg_maint_unpack_sql_state, in number1: i64, out value0: u64);
pg_request!(VacUpdateRelstats, sift_pg_maint_vac_update_relstats, in arg0: *mut u8, in arg1: *mut u8, in value1: u64);
pg_request!(VacuumDone, sift_pg_maint_vacuum_done, in arg0: *mut u8, in arg2: *mut u8);
pg_request!(VacuumLog, sift_pg_maint_vacuum_log, in arg0: *mut u8, in arg1: *mut u8, in arg2: *mut u8, in value1: u64);
pg_request!(VacuumOwes, sift_pg_maint_vacuum_owes, in arg0: *mut u8, in arg1: *mut u8, out value1: u64);
pg_request!(VacuumSeal, sift_pg_maint_vacuum_seal, in arg0: *mut u8, in arg2: *mut u8);
pg_request!(VacuumTruncate, sift_pg_maint_vacuum_truncate, in arg0: *mut u8, in arg2: *mut u8, out value1: u64);
pg_request!(Wait, sift_pg_maint_wait, in number1: i64);
pg_request!(WaitEvent, sift_pg_maint_wait_event, in number1: i64, in value0: u64, out value1: u64);
pg_request!(WorkerNap, sift_pg_maint_worker_nap, in number1: i64);
pg_request!(WorkerOk, sift_pg_maint_worker_ok, in arg0: *mut u8, in number1: i64, in number2: i64);
pg_request!(WorkerRegister, sift_pg_maint_worker_register, in arg0: *mut core::ffi::c_char, in arg1: *mut u8, in number1: i64, out value0: u64);
pg_request!(XactCallback, sift_pg_maint_xact_callback, in number1: i64);
