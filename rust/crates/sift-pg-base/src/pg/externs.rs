pub use crate::abi::externs::{MemoryContextDelete, sift_host_alloc_huge, sift_host_current_mcxt};
use crate::abi::pg_types::{
    CBufferUsageHead, CMallinfo2, CRelFileLocator, CRusage, CWalUsageHead, PgExitCb, PgSubXactCb,
    PgSyscacheCb, PgXactCb,
};
pub use crate::c::{sift_host_buffile_read_exact, sift_host_buffile_write};
use core::ffi::{c_char, c_int, c_long, c_void};
use sift_abi::{HostMemCtx, HostRel, HostSnap, PgBitmapset, PgDsaArea, SiftErrBuf, SiftStatus};
unsafe extern "C" {
    pub fn clamp_row_est(nrows: f64) -> f64;
    pub fn MemoryContextReset(cx: *mut HostMemCtx);
    pub fn MemoryContextSetParent(cx: *mut HostMemCtx, new_parent: *mut HostMemCtx);
    pub fn MemoryContextRegisterResetCallback(cx: *mut HostMemCtx, cb: *mut c_void);
    pub fn MemoryContextAllocExtended(
        cx: *mut HostMemCtx,
        size: usize,
        flags: c_int,
    ) -> *mut c_void;
    pub fn MemoryContextMemAllocated(cx: *mut HostMemCtx, recurse: bool) -> usize;
    pub fn MemoryContextStrdup(cx: *mut HostMemCtx, s: *const c_char) -> *mut c_char;
    pub fn pfree(ptr: *mut c_void);
    pub fn FreeErrorData(edata: *mut sift_abi::PgErrorData);
    pub fn FreeExecutorState(estate: *mut sift_abi::PgExecutorState);
    pub fn hash_destroy(hashp: *mut c_void);
    pub fn bms_is_subset(a: *const PgBitmapset, b: *const PgBitmapset) -> bool;
    pub fn bms_next_member(a: *const PgBitmapset, prevbit: c_int) -> c_int;
    pub fn bms_is_member(x: c_int, a: *const PgBitmapset) -> bool;
    pub fn bms_free(a: *mut PgBitmapset);
    pub fn GetCurrentTransactionId() -> u32;
    pub fn GetTopTransactionIdIfAny() -> u32;
    pub fn heap_free_minimal_tuple(mtup: *mut c_void);
    pub fn ResourceOwnerRelease(
        owner: *mut c_void,
        phase: c_int,
        is_commit: bool,
        is_top_level: bool,
    );
    pub fn ResourceOwnerDelete(owner: *mut c_void);
    pub fn BufFileClose(file: *mut c_void);
    pub fn BufferGetBlockNumber(buf: i32) -> u32;
    pub fn sift_in_vacuum() -> bool;
    pub fn sift_pg_is_parallel_worker() -> bool;
    pub fn sift_pg_lock_buffer(buffer: c_int, mode: c_int);
    pub fn ReleaseBuffer(buffer: c_int);
    pub fn UnlockReleaseBuffer(buffer: c_int);
    pub fn read_stream_end(stream: *mut c_void);
    pub fn try_relation_open(relid: u32, lockmode: c_int) -> *mut HostRel;
    pub fn relation_close(rel: *mut HostRel, lockmode: c_int);
    pub fn table_close(rel: *mut HostRel, lockmode: c_int);
    pub fn index_close(rel: *mut HostRel, lockmode: c_int);
    pub fn RelationClose(rel: *mut HostRel);
    pub fn LWLockInitialize(lock: *mut c_void, tranche_id: c_int);
    pub fn sift_pg_tranche_new(name: *const c_char) -> c_int;
    pub fn sift_pg_tranche_register(tranche: c_int, name: *const c_char);
    pub fn LWLockConditionalAcquire(lock: *mut c_void, mode: c_int) -> bool;
    pub fn LockRelease(tag: *const c_void, lockmode: c_int, session_lock: bool) -> bool;
    pub fn LockHeldByMe(tag: *const c_void, lockmode: c_int, session_lock: bool) -> bool;
    pub fn UnlockPage(rel: *mut HostRel, blkno: u32, lockmode: c_int);
    pub fn ConditionalLockPage(rel: *mut HostRel, blkno: u32, lockmode: c_int) -> bool;
    pub fn UnlockRelationForExtension(rel: *mut HostRel, lockmode: c_int);
    pub fn BarrierInit(barrier: *mut c_void, num_workers: c_int);
    pub fn BarrierAttach(barrier: *mut c_void) -> c_int;
    pub fn BarrierDetach(barrier: *mut c_void) -> bool;
    pub fn ConditionVariableInit(cv: *mut c_void);
    pub fn ConditionVariableBroadcast(cv: *mut c_void);
    pub fn ConditionVariablePrepareToSleep(cv: *mut c_void);
    pub fn ConditionVariableCancelSleep() -> bool;
    pub fn TerminateBackgroundWorker(handle: *mut c_void);
    pub fn WaitForBackgroundWorkerShutdown(handle: *mut c_void) -> c_int;
    pub fn WaitEventExtensionNew(name: *const c_char) -> u32;
    pub fn pgstat_get_wait_event(wait_event_info: u32) -> *const c_char;
    pub fn pgstat_report_activity(state: c_int, cmd_str: *const c_char);
    #[link_name = "pg_usleep"]
    fn pg_usleep_raw(microsec: c_long);
    pub fn UnlockRelation(rel: *mut HostRel, lockmode: c_int);
    pub fn UnlockRelationOid(relid: u32, lockmode: c_int);
    pub fn UnregisterSnapshot(snap: *mut HostSnap);
    pub fn ReadNextFullTransactionId() -> u64;
    pub fn hash_bytes(k: *const u8, keylen: c_int) -> u32;
    pub fn hash_bytes_extended(k: *const u8, keylen: c_int, seed: u64) -> u64;
    pub fn list_free(list: *mut sift_abi::PgList);
    pub fn qsort(
        base: *mut c_void,
        nmemb: usize,
        size: usize,
        compar: unsafe extern "C" fn(*const c_void, *const c_void) -> c_int,
    );
    pub fn get_opclass_family(opclass: u32) -> u32;
    pub fn get_am_name(amoid: u32) -> *mut c_char;
    pub fn get_rel_relkind(relid: u32) -> c_char;
    pub fn get_rel_name(relid: u32) -> *mut c_char;
    pub fn get_rel_namespace(relid: u32) -> u32;
    pub fn get_namespace_name(nspid: u32) -> *mut c_char;
    pub fn get_database_name(dbid: u32) -> *mut c_char;
    pub fn get_func_name(funcid: u32) -> *mut c_char;
    pub fn get_element_type(typid: u32) -> u32;
    pub fn get_op_opfamily_strategy(opno: u32, opfamily: u32) -> c_int;
    pub fn IndexGetRelation(index_id: u32, missing_ok: bool) -> u32;
    pub fn GetUserId() -> u32;
    pub fn GetSessionUserId() -> u32;
    pub fn GetOuterUserId() -> u32;
    pub fn has_privs_of_role(member: u32, role: u32) -> bool;
    pub fn GetCurrentSubTransactionId() -> u32;
    pub fn GetCurrentTimestamp() -> i64;
    pub fn GetCurrentStatementStartTimestamp() -> i64;
    pub fn GetCurrentCommandId(used: bool) -> u32;
    pub fn RecoveryInProgress() -> bool;
    pub fn pgstat_progress_update_param(index: c_int, val: i64);
    pub fn pgstat_progress_parallel_incr_param(index: c_int, incr: i64);
    pub fn pgstat_progress_update_multi_param(
        num_param: c_int,
        index: *const c_int,
        val: *const i64,
    );
    pub fn IsTransactionState() -> bool;
    pub fn IsInParallelMode() -> bool;
    pub fn GetTopFullTransactionIdIfAny() -> u64;
    pub fn get_hash_memory_limit() -> usize;
    pub fn CacheRegisterSyscacheCallback(cacheid: c_int, func: PgSyscacheCb, arg: usize);
    pub fn pg_prng_uint64_range(state: *mut c_void, rmin: u64, rmax: u64) -> u64;
    pub fn dsa_detach(area: *mut PgDsaArea);
    pub fn dsa_get_total_size(area: *mut PgDsaArea) -> usize;
    pub fn initStringInfo(str: *mut c_void);
    pub fn appendBinaryStringInfo(str: *mut c_void, data: *const c_char, datalen: c_int);
    pub fn DefineCustomIntVariable(
        name: *const c_char,
        short_desc: *const c_char,
        long_desc: *const c_char,
        value_addr: *mut c_int,
        boot_value: c_int,
        min_value: c_int,
        max_value: c_int,
        context: c_int,
        flags: c_int,
        check_hook: *mut c_void,
        assign_hook: *mut c_void,
        show_hook: *mut c_void,
    );
    pub fn DefineCustomStringVariable(
        name: *const c_char,
        short_desc: *const c_char,
        long_desc: *const c_char,
        value_addr: *mut *mut c_char,
        boot_value: *const c_char,
        context: c_int,
        flags: c_int,
        check_hook: *mut c_void,
        assign_hook: *mut c_void,
        show_hook: *mut c_void,
    );
    pub fn DefineCustomBoolVariable(
        name: *const c_char,
        short_desc: *const c_char,
        long_desc: *const c_char,
        value_addr: *mut bool,
        boot_value: bool,
        context: c_int,
        flags: c_int,
        check_hook: *mut c_void,
        assign_hook: *mut c_void,
        show_hook: *mut c_void,
    );
    pub fn SetConfigOption(
        name: *const c_char,
        value: *const c_char,
        context: c_int,
        source: c_int,
    );
    pub fn RegisterXactCallback(callback: PgXactCb, arg: *mut c_void);
    pub fn RegisterSubXactCallback(callback: PgSubXactCb, arg: *mut c_void);
    pub fn on_proc_exit(function: PgExitCb, arg: usize);
    pub fn before_shmem_exit(function: PgExitCb, arg: usize);
    pub fn standard_ExecutorStart(qd: *mut c_void, eflags: c_int);
    pub fn standard_ExecutorFinish(qd: *mut c_void);
    pub fn XidInMVCCSnapshot(xid: u32, snapshot: *mut HostSnap) -> bool;
    pub fn TransactionIdDidCommit(xid: u32) -> bool;
    pub fn TransactionIdDidAbort(xid: u32) -> bool;
    pub fn TransactionIdIsInProgress(xid: u32) -> bool;
    pub fn TransactionIdIsCurrentTransactionId(xid: u32) -> bool;
    pub fn smgrGetPendingDeletes(for_commit: bool, ptr: *mut *mut CRelFileLocator) -> c_int;
    pub fn CommandCounterIncrement();
    pub fn LogAccessExclusiveLock(db_oid: u32, rel_oid: u32);
    pub fn pg_mbstrlen_with_len(mbstr: *const c_char, limit: c_int) -> c_int;
    pub fn getrusage(who: c_int, usage: *mut CRusage) -> c_int;
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    pub fn malloc_trim(pad: usize) -> c_int;
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    pub fn mallinfo2() -> CMallinfo2;
    pub fn sigfillset(set: *mut c_void) -> c_int;
    pub fn sigdelset(set: *mut c_void, signum: c_int) -> c_int;
    pub fn pthread_sigmask(how: c_int, set: *const c_void, oldset: *mut c_void) -> c_int;
    pub fn pthread_atfork(
        prepare: Option<unsafe extern "C" fn()>,
        parent: Option<unsafe extern "C" fn()>,
        child: Option<unsafe extern "C" fn()>,
    ) -> c_int;
    pub fn kill(pid: c_int, sig: c_int) -> c_int;
    pub fn sift_host_pg_mcxt_create_small(
        parent: *mut HostMemCtx,
        name: *const c_char,
        out: *mut *mut HostMemCtx,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_host_pg_mcxt_reset(cx: *mut HostMemCtx, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_host_pg_mcxt_delete(cx: *mut HostMemCtx, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_r3_host_rel_name(rel: *mut HostRel) -> *const c_char;
    pub fn sift_r3_host_rel_oid(rel: *mut HostRel) -> u32;
    pub fn sift_r3_host_now_us() -> i64;
    pub fn sift_r3_host_check_interrupts(err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_r3_host_alloc_exact_cx(
        parent: *mut HostMemCtx,
        name: *const c_char,
        out: *mut *mut HostMemCtx,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_host_cache_create_child(
        parent: *mut HostMemCtx,
        name: *const c_char,
        out: *mut *mut HostMemCtx,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_host_mcxt_allocated(cx: *mut HostMemCtx, recurse: bool) -> usize;
    pub fn sift_r3_host_mcxt_chunk_ctx(ptr: *mut c_void) -> *mut HostMemCtx;
    pub fn sift_r3_host_read_next_fxid() -> u64;
    pub fn sift_r3_host_recovery_in_progress() -> bool;
    pub fn sift_shm_host_lwlock_acq(lock: *mut c_void, exclusive: bool);
    pub fn sift_shm_host_lwlock_rel(lock: *mut c_void);
    pub fn sift_shm_host_spin_lock(lock: *mut c_void);
    pub fn sift_shm_host_spin_unlock(lock: *mut c_void);
    pub fn sift_shm_host_dsa_addr(area: *mut PgDsaArea, dp: u64) -> *mut c_void;
    pub fn sift_shm_host_dsa_alloc_nooom(area: *mut PgDsaArea, bytes: usize) -> u64;
    pub fn sift_shm_host_dsa_alloc_zero_nooom(area: *mut PgDsaArea, bytes: usize) -> u64;
    pub fn sift_shm_host_dsa_free(area: *mut PgDsaArea, dp: u64);
    pub fn sift_shm_host_backoff_no_cfi(spins: *mut u32);
    pub fn sift_par_host_pfree(p: *mut c_void);
    pub fn sift_pg_tbl_rel_name(rel: *mut HostRel) -> *const c_char;
    pub fn sift_rs_owned_drop(slot: *mut c_void);
    pub fn sift_library_build() -> *const c_char;
    pub fn sift_cf2_rt_spin_init(lock: *mut c_void);
    pub fn sift_cf2_rt_spin_acquire(lock: *mut c_void);
    pub fn sift_cf2_rt_spin_release(lock: *mut c_void);
    pub fn sift_col_delta_part_map_free(source: *mut c_void);
    pub fn sift_crc32c(data: *const c_void, len: usize) -> u32;
    pub fn sift_f2_inval_hits(relhash: u32, hashvalue: u32) -> bool;
    pub fn sift_f2_invalidator_register(cb: unsafe extern "C" fn(u32));
    pub fn sift_f2_rel_hash(rel: *mut HostRel) -> u32;
    pub fn sift_f2_scope_note(mode: *const c_char, built: bool);
    pub fn sift_f2agg_mcxt_create(
        parent: *mut HostMemCtx,
        name: *const c_char,
        err: *mut SiftErrBuf,
    ) -> *mut HostMemCtx;
    pub fn sift_f2e_pg_collation_ascii_lower(collid: u32, err: *mut SiftErrBuf) -> bool;
    pub fn sift_f2e_pg_collation_deterministic(collid: u32, err: *mut SiftErrBuf) -> bool;
    pub fn sift_f2e_pg_totals_phase_visit(which: c_int);
    pub fn sift_f2e_pg_varlena_bytes(p: *const c_char, len_out: *mut u32) -> *const c_char;
    pub fn sift_fc_host_my_pid() -> i32;
    pub fn sift_fsm_scanned_here(rel: *mut HostRel) -> bool;
    pub fn sift_host_pg_blk_read_copy(
        rel: *mut HostRel,
        blk: u32,
        bas: *mut c_void,
        dst: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[link_name = "sift_pg_try_call"]
    pub fn sift_host_try_thunk(
        thunk: unsafe extern "C" fn(*mut c_void),
        arg: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_manifest_new_gen(rel: *mut HostRel, n: u32) -> u64;
    pub fn sift_catalog_write_ok() -> bool;
    pub fn sift_pg_raise_status(frame: *mut c_void, st: SiftStatus, err: *const SiftErrBuf) -> !;
    pub fn sift_pg_xid_precedes(a: u32, b: u32) -> bool;
    pub fn sift_shm_first(name: *const c_char, reason: *const c_char) -> bool;
    pub fn sift_tbl_is_table(rel: *mut HostRel) -> bool;
    #[cfg(feature = "testing")]
    pub fn sift_test_phase_wait(phase: c_int);
    pub fn sift_xid_unassignable() -> bool;
    pub static sift_dead_rewrite_pct: c_int;
    pub static sift_format_version: c_int;
    pub static sift_format_write_ceiling: c_int;
    pub static mut work_mem: c_int;
    pub static mut maintenance_work_mem: c_int;
    pub static mut autovacuum_work_mem: c_int;
    pub static mut MaxConnections: c_int;
    pub static mut MyDatabaseId: u32;
    pub static mut MyProcPid: c_int;
    pub static mut MyProcNumber: c_int;
    pub static mut MyStartTimestamp: i64;
    pub static mut ParallelWorkerNumber: c_int;
    pub static mut io_combine_limit: c_int;
    pub static mut effective_io_concurrency: c_int;
    pub static mut max_worker_processes: c_int;
    pub static mut max_parallel_workers: c_int;
    pub static mut max_parallel_workers_per_gather: c_int;
    pub static mut parallel_leader_participation: bool;
    pub static mut CurrentResourceOwner: *mut c_void;
    pub static mut CurrentMemoryContext: *mut HostMemCtx;
    pub static mut TopMemoryContext: *mut HostMemCtx;
    pub static mut MessageContext: *mut c_void;
    pub fn hash_seq_init(st: *mut c_void, ht: *mut c_void);
    pub fn hash_seq_search(st: *mut c_void) -> *mut c_void;
    pub static mut TopTransactionContext: *mut HostMemCtx;
    pub static mut CacheMemoryContext: *mut HostMemCtx;
    pub static mut InterruptPending: c_int;
    pub static mut InterruptHoldoffCount: u32;
    pub static mut QueryCancelPending: c_int;
    pub static mut QueryCancelHoldoffCount: u32;
    pub static mut ProcDiePending: c_int;
    pub static mut error_context_stack: *mut c_void;
    pub static mut IsUnderPostmaster: bool;
    pub static mut MyBackendType: c_int;
    pub static mut SharedInvalidMessageCounter: u64;
    pub static mut pg_global_prng_state: [u64; 2];
    pub static mut pgBufferUsage: CBufferUsageHead;
    pub static mut pgWalUsage: CWalUsageHead;
}
#[cfg(feature = "testing")]
std::thread_local! {
    pub static SLEEP_COUNT: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
}
pub unsafe fn pg_usleep(microsec: c_long) {
    #[cfg(feature = "testing")]
    SLEEP_COUNT.set(SLEEP_COUNT.get() + 1);
    unsafe { pg_usleep_raw(microsec) }
}
unsafe extern "C" {
    pub fn sift_pg_f2agg_mem_end(arg0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_pg_f2exec_agg_bq_filter(
        arg0: *mut c_void,
        arg1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_pg_f2scan_agg_pgexpr_item(
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_pg_f2scan_agg_preagg_attach(
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_pg_f2scan_agg_star_scan_end(
        arg0: *mut c_void,
        arg1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_pg_f2scan_agg_vet_begin(
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
        arg3: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_pg_f2scan_agg_vet_end(arg0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_pg_f2scan_f2_pin_unhold(arg0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_pg_f2scan_f2_store_scan_close(
        arg0: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_pg_f2scan_stage_flush(arg0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_pg_f2scan_un_emit_arith_pairs(
        arg0: *mut c_void,
        arg1: u32,
        arg2: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_pg_f2scan_un_emit_pg_pairs(
        arg0: *mut c_void,
        arg1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_pg_index_close(arg0: *mut c_void, arg1: i32, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_pg_index_endscan(arg0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_pg_index_rescan(
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_pg_list_free(arg0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_pg_minimal_slot(
        desc: *mut c_void,
        out: *mut *mut sift_abi::HostSlot,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_pg_relation_close(arg0: *mut c_void, arg1: i32, err: *mut SiftErrBuf)
    -> SiftStatus;
}
