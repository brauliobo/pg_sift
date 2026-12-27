mod snapshot;
mod worker;
use crate::maint::pg::snapshot::*;
use crate::maint::pg::worker::*;
use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

pub(crate) trait Request {
    unsafe fn call(&mut self, err: *mut SiftErrBuf) -> SiftStatus;
    fn execute(&mut self) -> Result<(), SiftError> {
        unsafe { sift_pg_base::host_result!(self.call()) }
    }
}
macro_rules! request {
 ($name:ident { $($field:ident: $ty:ty),* } |$a:ident,$err:ident| $call:expr) => {
  #[derive(Default)]
  pub(crate) struct $name { $(pub(crate) $field:$ty,)* }
  impl Request for $name {
   unsafe fn call(&mut self,$err:*mut SiftErrBuf)->SiftStatus {
    let $a=self;
    unsafe { $call }
   }

  }
 };
}
request!(AmOidIsDerived { arg0: *mut c_void, number1: i64, number2: i64 } |a, err| sift_pg_maint_am_oid_is_derived(a.arg0, a.number1, a.number2, err));
request!(
    ApiAmByOid {
        number1: i64,
        value0: u64,
        value1: u64,
        value2: u64
    } | a,
    err | sift_pg_maint_api_am_by_oid(
        &raw mut a.number1,
        &raw mut a.value0,
        a.value1,
        a.value2,
        err
    )
);
request!(ApiCheckDesc { arg0: *mut c_void, arg1: *mut c_void, number1: i64, number2: i64 } |a, err| sift_pg_maint_api_check_desc(a.arg0, a.arg1, a.number1, a.number2, err));
request!(ApiCheckDesc52 { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, number1: i64, value0: u64, value1: u64, value2: u64 } |a, err| sift_pg_maint_api_check_desc_5_2(a.arg0, a.arg1, a.arg2, a.number1, &raw mut a.value0, a.value1, a.value2, err));
request!(BulkdeleteTomb { arg0: *mut c_void, arg1: *mut c_void, number1: i64 } |a, err| sift_pg_maint_bulkdelete_tomb(a.arg0, a.arg1, a.number1, err));
request!(
    CacheCreateContext {} | _a,
    err | sift_pg_maint_cache_create_context(err)
);
request!(CastNode { arg0: *mut c_void, value1: u64, value2: u64 } |a, err| sift_pg_maint_cast_node(a.arg0, &raw mut a.value1, &raw mut a.value2, err));
request!(
    CheckForInterrupts {} | _a,
    err | sift_pg_maint_check_for_interrupts(err)
);
request!(Claim { arg0: *mut c_void, value0: u64 } |a, err| sift_pg_maint_claim(a.arg0, a.value0, err));
request!(
    CommitTransactionCommand {} | _a,
    err | sift_pg_maint_commit_transaction_command(err)
);
request!(CstringToText { arg0: *mut c_void, value0: u64 } |a, err| sift_pg_maint_cstring_to_text(a.arg0, &raw mut a.value0, err));
request!(DerivedReclaim { arg0: *mut c_void, arg1: *mut c_void, value1: u64 } |a, err| sift_pg_maint_derived_reclaim(a.arg0, a.arg1, &raw mut a.value1, err));
request!(
    DerivedStep {
        value1: u64,
        value2: u64
    } | a,
    err | sift_pg_maint_derived_step(&raw mut a.value1, a.value2, err)
);
request!(DirPartReplace { arg0: *mut c_void, arg1: *mut c_void, number1: i64, number2: i64 } |a, err| sift_pg_maint_dir_part_replace(a.arg0, a.arg1, a.number1, a.number2, err));
request!(DirPublish { arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void, number1: i64, number2: i64 } |a, err| sift_pg_maint_dir_publish(a.arg1, a.arg2, a.arg3, a.arg4, a.number1, a.number2, err));
request!(DirRead { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, number1: i64, number2: i64, value0: u64, value1: u64 } |a, err| sift_pg_maint_dir_read(a.arg0, &raw mut a.arg1, &raw mut a.arg2, &raw mut a.number1, &raw mut a.number2, &raw mut a.value0, &raw mut a.value1, err));
request!(DirUpdate { arg0: *mut c_void } |a, err| sift_pg_maint_dir_update(a.arg0, err));
request!(DsmCodeId { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, value0: u64, value1: u64, value2: u64 } |a, err| sift_pg_maint_dsm_code_id(a.arg0, a.arg1, a.arg2, a.arg3, a.value0, a.value1, &raw mut a.value2, err));
request!(DsmTry { arg1: *mut c_void, value0: u64, value1: u64 } |a, err| sift_pg_maint_dsm_try(a.arg1, &raw mut a.value0, a.value1, err));
request!(Elog {} | _a, err | sift_pg_maint_elog(err));
request!(
    Elog25 { number1: i64 } | a,
    err | sift_pg_maint_elog_2_5(a.number1, err)
);
request!(
    Elog252 {
        number1: i64,
        value1: u64,
        value2: u64
    } | a,
    err | sift_pg_maint_elog_2_5_2(a.number1, a.value1, a.value2, err)
);
request!(
    Ereport {
        number2: i64,
        value1: u64
    } | a,
    err | sift_pg_maint_ereport(a.number2, a.value1, err)
);
request!(
    GetLatestSnapshot {
        number1: i64,
        value0: u64
    } | a,
    err | sift_pg_maint_get_latest_snapshot(a.number1, &raw mut a.value0, err)
);
request!(
    GucMalloc {
        value1: u64,
        value2: u64
    } | a,
    err | sift_pg_maint_guc_malloc(&raw mut a.value1, a.value2, err)
);
request!(Horizon { arg0: *mut c_void, value0: u64 } |a, err| sift_pg_maint_horizon(a.arg0, &raw mut a.value0, err));
request!(IndexClose { arg0: *mut c_void, number1: i64 } |a, err| sift_pg_maint_index_close(a.arg0, a.number1, err));
request!(
    IndexGetRelation {
        number1: i64,
        value1: u64,
        value2: u64,
        value3: u64
    } | a,
    err | sift_pg_maint_index_get_relation(
        a.number1,
        a.value1,
        &raw mut a.value2,
        &raw mut a.value3,
        err
    )
);
request!(IndexKnownOut { arg0: *mut c_void, arg1: *mut c_void, number1: i64, value1: u64 } |a, err| sift_pg_maint_index_known_out(a.arg0, a.arg1, a.number1, &raw mut a.value1, err));
request!(IndexOut { arg0: *mut c_void, value0: u64, value2: u64 } |a, err| sift_pg_maint_index_out(a.arg0, &raw mut a.value0, a.value2, err));
request!(IsIndex { arg0: *mut c_void, arg1: *mut c_void, value0: u64 } |a, err| sift_pg_maint_is_index(a.arg0, a.arg1, &raw mut a.value0, err));
request!(LockPage { arg0: *mut c_void, number1: i64, value0: u64, value1: u64 } |a, err| sift_pg_maint_lock_page(a.arg0, a.number1, a.value0, &raw mut a.value1, err));
request!(LogMaint { arg0: *mut c_void, arg1: *mut c_void, number1: i64, number2: i64, value0: u64, value1: u64, value2: u64 } |a, err| sift_pg_maint_log_maint(a.arg0, a.arg1, a.number1, a.number2, a.value0, a.value1, a.value2, err));
request!(LogStall { arg0: *mut c_void, number1: i64 } |a, err| sift_pg_maint_log_stall(a.arg0, a.number1, err));
request!(MaintBufferAboveShrink { arg0: *mut c_void, arg2: *mut c_void, number1: i64, value1: u64 } |a, err| sift_pg_maint_maint_buffer_above_shrink(a.arg0, a.arg2, a.number1, &raw mut a.value1, err));
request!(MaintReportFallback { arg2: *mut c_void, number1: i64, value1: u64, value2: u64 } |a, err| sift_pg_maint_maint_report_fallback(a.arg2, a.number1, a.value1, a.value2, err));
request!(MaintRescanDatabase { arg0: *mut c_void } |a, err| sift_pg_maint_maint_rescan_database(a.arg0, err));
request!(MaintRun { arg0: *mut c_void, arg1: *mut c_void, number1: i64, value1: u64 } |a, err| sift_pg_maint_maint_run(a.arg0, a.arg1, &raw mut a.number1, a.value1, err));
request!(MaintSpaceBudget { arg2: *mut c_void, number1: i64, number2: i64, value1: u64 } |a, err| sift_pg_maint_maint_space_budget(a.arg2, a.number1, a.number2, &raw mut a.value1, err));
request!(MaintSpaceRounds { arg2: *mut c_void, number1: i64, value1: u64 } |a, err| sift_pg_maint_maint_space_rounds(a.arg2, a.number1, a.value1, err));
request!(MaintStepFailed { arg0: *mut c_void, arg1: *mut c_void, number1: i64 } |a, err| sift_pg_maint_maint_step_failed(a.arg0, a.arg1, a.number1, err));
request!(MaintStorageFailed { arg0: *mut c_void, arg1: *mut c_void } |a, err| sift_pg_maint_maint_storage_failed(a.arg0, a.arg1, err));
request!(MaintStorageStep { arg0: *mut c_void, arg1: *mut c_void, value1: u64 } |a, err| sift_pg_maint_maint_storage_step(a.arg0, a.arg1, &raw mut a.value1, err));
request!(MaintWakeHere { arg0: *mut c_void, number1: i64, value1: u64, value2: u64, value3: u64, value4: u64 } |a, err| sift_pg_maint_maint_wake_here(a.arg0, a.number1, a.value1, a.value2, a.value3, a.value4, err));
request!(MaintainF2 { arg0: *mut c_void, number1: i64, number2: i64, value1: u64, value2: u64, value3: u64 } |a, err| sift_pg_maint_maintain_f2(a.arg0, &raw mut a.number1, &raw mut a.number2, &raw mut a.value1, a.value2, a.value3, err));
request!(
    MayInspectRel {
        value0: u64,
        value1: u64,
        value2: u64
    } | a,
    err | sift_pg_maint_may_inspect_rel(&raw mut a.value0, a.value1, a.value2, err)
);
request!(MemAllocsetCreate { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, number1: i64 } |a, err| sift_pg_maint_mem_allocset_create(a.arg0, &raw mut a.arg1, a.arg2, a.number1, err));
request!(MemAssertWithin { arg0: *mut c_void } |a, err| sift_pg_maint_mem_assert_within(a.arg0, err));
request!(
    MemBudgetBytes {
        number1: i64,
        number2: i64,
        value0: u64
    } | a,
    err | sift_pg_maint_mem_budget_bytes(a.number1, a.number2, &raw mut a.value0, err)
);
request!(MemInitSub { arg0: *mut c_void, arg1: *mut c_void } |a, err| sift_pg_maint_mem_init_sub(a.arg0, a.arg1, err));
request!(MergeLocked { arg0: *mut c_void, arg1: *mut c_void, value1: u64, value2: u64 } |a, err| sift_pg_maint_merge_locked(a.arg0, a.arg1, &raw mut a.value1, a.value2, err));
request!(MergeNext { arg0: *mut c_void, arg1: *mut c_void, number2: i64, value0: u64, value1: u64, value2: u64 } |a, err| sift_pg_maint_merge_next(a.arg0, a.arg1, a.number2, &raw mut a.value0, a.value1, &raw mut a.value2, err));
request!(MetaPeekFormat { arg0: *mut c_void, value1: u64 } |a, err| sift_pg_maint_meta_peek_format(a.arg0, &raw mut a.value1, err));
request!(MetaUpdate { arg0: *mut c_void, number1: i64 } |a, err| sift_pg_maint_meta_update(a.arg0, &raw mut a.number1, err));
request!(
    PopActiveSnapshot {} | _a,
    err | sift_pg_maint_pop_active_snapshot(err)
);
request!(
    Pqsignal { number1: i64 } | a,
    err | sift_pg_maint_pqsignal(a.number1, err)
);
request!(PrevUtility { arg0: *mut c_void } |a, err| sift_pg_maint_prev_utility(a.arg0, err));
request!(
    PrevUtility43 {} | _a,
    err | sift_pg_maint_prev_utility_4_3(err)
);
request!(
    ProcessConfigFile { value1: u64 } | a,
    err | sift_pg_maint_process_config_file(a.value1, err)
);
request!(ProgressBegin { arg0: *mut c_void, arg1: *mut c_void, number1: i64, value0: u64 } |a, err| sift_pg_maint_progress_begin(a.arg0, a.arg1, a.number1, &raw mut a.value0, err));
request!(PromoteNext { arg0: *mut c_void, arg1: *mut c_void, value0: u64, value1: u64 } |a, err| sift_pg_maint_promote_next(a.arg0, a.arg1, &raw mut a.value0, &raw mut a.value1, err));
request!(Pstrdup { arg0: *mut c_void, value0: u64 } |a, err| sift_pg_maint_pstrdup(a.arg0, &raw mut a.value0, err));
request!(
    PushActiveSnapshot {} | _a,
    err | sift_pg_maint_push_active_snapshot(err)
);
request!(QuarantineRun { arg0: *mut c_void, arg1: *mut c_void, number1: i64, value1: u64 } |a, err| sift_pg_maint_quarantine_run(a.arg0, a.arg1, a.number1, &raw mut a.value1, err));
request!(Recycle { arg2: *mut c_void } |a, err| sift_pg_maint_recycle(a.arg2, err));
request!(RefusePartitionedIndex { arg0: *mut c_void, value0: u64 } |a, err| sift_pg_maint_refuse_partitioned_index(a.arg0, a.value0, err));
request!(RelMissing { arg0: *mut c_void, number1: i64, number2: i64, value0: u64, value1: u64, value2: u64 } |a, err| sift_pg_maint_rel_missing(&raw mut a.arg0, a.number1, a.number2, a.value0, a.value1, &raw mut a.value2, err));
request!(
    RelMustExist {
        value1: u64,
        value2: u64
    } | a,
    err | sift_pg_maint_rel_must_exist(&raw mut a.value1, a.value2, err)
);
request!(RelationClose { arg0: *mut c_void, number1: i64 } |a, err| sift_pg_maint_relation_close(a.arg0, a.number1, err));
request!(RelationGetNumberOfBlocks { arg0: *mut c_void, value1: u64 } |a, err| sift_pg_maint_relation_get_number_of_blocks(a.arg0, &raw mut a.value1, err));
request!(RelationGetRelid { arg0: *mut c_void, number1: i64, value0: u64, value1: u64, value2: u64 } |a, err| sift_pg_maint_relation_get_relid(a.arg0, &raw mut a.number1, &raw mut a.value0, &raw mut a.value1, &raw mut a.value2, err));
request!(RequireWritable { arg0: *mut c_void } |a, err| sift_pg_maint_require_writable(a.arg0, err));
request!(ResultRow { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, value0: u64 } |a, err| sift_pg_maint_result_row(a.arg0, a.arg1, a.arg2, &raw mut a.value0, err));
request!(RewriteDue { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, value0: u64 } |a, err| sift_pg_maint_rewrite_due(a.arg0, a.arg1, &raw mut a.arg2, &raw mut a.value0, err));
request!(RsMaintVaccleanupBodyCb { arg0: *mut c_void, arg1: *mut c_void, number1: i64, number2: i64, value1: u64 } |a, err| sift_pg_maint_rs_maint_vaccleanup_body_cb(a.arg0, a.arg1, a.number1, a.number2, a.value1, err));
request!(Seal { arg0: *mut c_void, arg1: *mut c_void, value0: u64 } |a, err| sift_pg_maint_seal(a.arg0, a.arg1, &raw mut a.value0, err));
request!(
    SetCurrentStatementStartTimestamp {} | _a,
    err | sift_pg_maint_set_current_statement_start_timestamp(err)
);
request!(
    SetLocktagAdvisory {
        number1: i64,
        value0: u64,
        value1: u64,
        value2: u64
    } | a,
    err | sift_pg_maint_set_locktag_advisory(a.number1, a.value0, a.value1, &raw mut a.value2, err)
);
request!(
    ShmExitAfterConnect { value1: u64 } | a,
    err | sift_pg_maint_shm_exit_after_connect(a.value1, err)
);
request!(
    ShmExitAfterConnect42 {} | _a,
    err | sift_pg_maint_shm_exit_after_connect_4_2(err)
);
request!(
    ShmRegisterBeforeExit { number1: i64 } | a,
    err | sift_pg_maint_shm_register_before_exit(a.number1, err)
);
request!(SiftDamageOtherData { arg0: *mut c_void, arg1: *mut c_void, number1: i64, number2: i64, value0: u64, value1: u64, value2: u64, value3: u64, value4: u64 } |a, err| sift_pg_maint_sift_damage_other_data(a.arg0, a.arg1, a.number1, a.number2, a.value0, a.value1, a.value2, a.value3, a.value4, err));
request!(SiftMaintStepFn { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, value1: u64 } |a, err| sift_pg_maint_sift_maint_step_fn(a.arg0, a.arg1, a.arg2, &raw mut a.value1, err));
request!(SiftPacerTier { arg0: *mut c_void, number1: i64 } |a, err| sift_pg_maint_sift_pacer_tier(a.arg0, a.number1, err));
request!(SiftTestGate { arg0: *mut c_void, arg2: *mut c_void } |a, err| sift_pg_maint_sift_test_gate(a.arg0, a.arg2, err));
request!(SiftWorkerStep { arg0: *mut c_void, number1: i64, value1: u64, value2: u64, value3: u64 } |a, err| sift_pg_maint_sift_worker_step(a.arg0, a.number1, &raw mut a.value1, a.value2, a.value3, err));
request!(StoreImmutableExtents { arg0: *mut c_void, arg1: *mut c_void, number1: i64, value0: u64 } |a, err| sift_pg_maint_store_immutable_extents(a.arg0, a.arg1, &raw mut a.number1, &raw mut a.value0, err));
request!(
    Strcmp { value1: u64 } | a,
    err | sift_pg_maint_strcmp(&raw mut a.value1, err)
);
request!(Switched { arg0: *mut c_void, arg1: *mut c_void } |a, err| sift_pg_maint_switched(a.arg0, a.arg1, err));
request!(Switching { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, number1: i64 } |a, err| sift_pg_maint_switching(a.arg0, a.arg1, a.arg2, a.number1, err));
request!(TableOpen { arg0: *mut c_void, arg1: *mut c_void, value1: u64, value2: u64 } |a, err| sift_pg_maint_table_open(&raw mut a.arg0, &raw mut a.arg1, a.value1, a.value2, err));
request!(
    TestMaintSnapshotGate { number1: i64 } | a,
    err | sift_pg_maint_test_maint_snapshot_gate(a.number1, err)
);
request!(
    TestPhaseWait { value1: u64 } | a,
    err | sift_pg_maint_test_phase_wait(a.value1, err)
);
request!(TestWait {} | _a, err | sift_pg_maint_test_wait(err));
request!(
    TryRelationOpen {
        value1: u64,
        value2: u64
    } | a,
    err | sift_pg_maint_try_relation_open(&raw mut a.value1, a.value2, err)
);
request!(TuplestorePutvalues { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void } |a, err| sift_pg_maint_tuplestore_putvalues(a.arg0, a.arg1, a.arg2, err));
request!(
    U64FromFullTransactionId { value0: u64 } | a,
    err | sift_pg_maint_u64from_full_transaction_id(&raw mut a.value0, err)
);
request!(
    UnpackSqlState {
        number1: i64,
        value0: u64
    } | a,
    err | sift_pg_maint_unpack_sql_state(a.number1, &raw mut a.value0, err)
);
request!(VacUpdateRelstats { arg0: *mut c_void, arg1: *mut c_void, value1: u64 } |a, err| sift_pg_maint_vac_update_relstats(a.arg0, a.arg1, a.value1, err));
request!(VacuumDone { arg0: *mut c_void, arg2: *mut c_void } |a, err| sift_pg_maint_vacuum_done(a.arg0, a.arg2, err));
request!(VacuumLog { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, value1: u64 } |a, err| sift_pg_maint_vacuum_log(a.arg0, a.arg1, a.arg2, a.value1, err));
request!(VacuumOwes { arg0: *mut c_void, arg1: *mut c_void, value1: u64 } |a, err| sift_pg_maint_vacuum_owes(a.arg0, a.arg1, &raw mut a.value1, err));
request!(VacuumSeal { arg0: *mut c_void, arg2: *mut c_void } |a, err| sift_pg_maint_vacuum_seal(a.arg0, a.arg2, err));
request!(VacuumTruncate { arg0: *mut c_void, arg2: *mut c_void, value1: u64 } |a, err| sift_pg_maint_vacuum_truncate(a.arg0, a.arg2, &raw mut a.value1, err));
request!(
    Wait { number1: i64 } | a,
    err | sift_pg_maint_wait(a.number1, err)
);
request!(
    WaitEvent {
        number1: i64,
        value0: u64,
        value1: u64
    } | a,
    err | sift_pg_maint_wait_event(a.number1, a.value0, &raw mut a.value1, err)
);
request!(
    WorkerNap { number1: i64 } | a,
    err | sift_pg_maint_worker_nap(a.number1, err)
);
request!(WorkerOk { arg0: *mut c_void, number1: i64, number2: i64 } |a, err| sift_pg_maint_worker_ok(a.arg0, a.number1, a.number2, err));
request!(WorkerRegister { arg0: *mut c_void, arg1: *mut c_void, number1: i64, value0: u64 } |a, err| sift_pg_maint_worker_register(a.arg0, a.arg1, a.number1, &raw mut a.value0, err));
request!(
    XactCallback { number1: i64 } | a,
    err | sift_pg_maint_xact_callback(a.number1, err)
);
