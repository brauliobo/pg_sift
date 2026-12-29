pub use crate::abi::externs::{MemoryContextDelete, sift_host_alloc_huge, sift_host_current_mcxt};
#[cfg(all(target_os = "linux", target_env = "gnu"))]
use crate::abi::pg_types::CMallinfo2;
use crate::abi::pg_types::{
    CBufferUsageHead, CRelFileLocator, CRusage, CWalUsageHead, PgExitCb, PgSubXactCb, PgSyscacheCb,
    PgXactCb,
};
pub use crate::c::{sift_host_buffile_read_exact, sift_host_buffile_write};
use core::ffi::{c_char, c_int, c_long, c_void};
use sift_abi::handles::{
    BufferAccessStrategyData, GucExtra, LWLock, SiftColDeltaPartMap, SiftFfiFrame, SiftRsOwned,
};
use sift_abi::{HostMemCtx, HostRel, HostSnap, PgBitmapset, PgDsaArea, SiftErrBuf, SiftStatus};
unsafe extern "C" {
    pub fn clamp_row_est(nrows: f64) -> f64;
    pub fn MemoryContextReset(cx: *mut HostMemCtx);
    pub fn MemoryContextSetParent(cx: *mut HostMemCtx, new_parent: *mut HostMemCtx);
    pub fn MemoryContextRegisterResetCallback(
        cx: *mut HostMemCtx,
        cb: *mut sift_abi::handles::MemoryContextCallback,
    );
    pub fn MemoryContextAllocExtended(cx: *mut HostMemCtx, size: usize, flags: c_int) -> *mut u8;
    pub fn MemoryContextMemAllocated(cx: *mut HostMemCtx, recurse: bool) -> usize;
    pub fn MemoryContextStrdup(cx: *mut HostMemCtx, s: *const c_char) -> *mut c_char;
    pub fn pfree(ptr: *mut u8);
    pub fn FreeErrorData(edata: *mut sift_abi::PgErrorData);
    pub fn FreeExecutorState(estate: *mut sift_abi::PgExecutorState);
    pub fn hash_destroy(hashp: *mut sift_abi::handles::HTAB);
    pub fn bms_is_subset(a: *const PgBitmapset, b: *const PgBitmapset) -> bool;
    pub fn bms_next_member(a: *const PgBitmapset, prevbit: c_int) -> c_int;
    pub fn bms_is_member(x: c_int, a: *const PgBitmapset) -> bool;
    pub fn bms_free(a: *mut PgBitmapset);
    pub fn GetCurrentTransactionId() -> u32;
    pub fn GetTopTransactionIdIfAny() -> u32;
    pub fn heap_free_minimal_tuple(mtup: *mut sift_abi::handles::MinimalTupleData);
    pub fn ResourceOwnerRelease(
        owner: *mut sift_abi::handles::ResourceOwnerData,
        phase: c_int,
        is_commit: bool,
        is_top_level: bool,
    );
    pub fn ResourceOwnerDelete(owner: *mut sift_abi::handles::ResourceOwnerData);
    pub fn BufFileClose(file: *mut sift_abi::HostBufFile);
    pub fn BufferGetBlockNumber(buf: i32) -> u32;
    pub fn sift_in_vacuum() -> bool;
    pub fn sift_pg_is_parallel_worker() -> bool;
    pub fn sift_pg_lock_buffer(buffer: c_int, mode: c_int);
    pub fn ReleaseBuffer(buffer: c_int);
    pub fn UnlockReleaseBuffer(buffer: c_int);
    pub fn read_stream_end(stream: *mut sift_abi::HostReadStream);
    pub fn try_relation_open(relid: u32, lockmode: c_int) -> *mut HostRel;
    pub fn relation_close(rel: *mut HostRel, lockmode: c_int);
    pub fn table_close(rel: *mut HostRel, lockmode: c_int);
    pub fn index_close(rel: *mut HostRel, lockmode: c_int);
    pub fn RelationClose(rel: *mut HostRel);
    pub fn LWLockInitialize(lock: *mut LWLock, tranche_id: c_int);
    pub fn sift_pg_tranche_new(name: *const c_char) -> c_int;
    pub fn sift_pg_tranche_register(tranche: c_int, name: *const c_char);
    pub fn LWLockConditionalAcquire(lock: *mut LWLock, mode: c_int) -> bool;
    pub fn LockRelease(
        tag: *const sift_abi::handles::LOCKTAG,
        lockmode: c_int,
        session_lock: bool,
    ) -> bool;
    pub fn LockHeldByMe(
        tag: *const sift_abi::handles::LOCKTAG,
        lockmode: c_int,
        session_lock: bool,
    ) -> bool;
    pub fn UnlockPage(rel: *mut HostRel, blkno: u32, lockmode: c_int);
    pub fn ConditionalLockPage(rel: *mut HostRel, blkno: u32, lockmode: c_int) -> bool;
    pub fn UnlockRelationForExtension(rel: *mut HostRel, lockmode: c_int);
    pub fn BarrierInit(barrier: *mut sift_abi::handles::Barrier, num_workers: c_int);
    pub fn BarrierAttach(barrier: *mut sift_abi::handles::Barrier) -> c_int;
    pub fn BarrierDetach(barrier: *mut sift_abi::handles::Barrier) -> bool;
    pub fn ConditionVariableInit(cv: *mut sift_abi::handles::ConditionVariable);
    pub fn ConditionVariableBroadcast(cv: *mut sift_abi::handles::ConditionVariable);
    pub fn ConditionVariablePrepareToSleep(cv: *mut sift_abi::handles::ConditionVariable);
    pub fn ConditionVariableCancelSleep() -> bool;
    pub fn TerminateBackgroundWorker(handle: *mut sift_abi::handles::BackgroundWorkerHandle);
    pub fn WaitForBackgroundWorkerShutdown(
        handle: *mut sift_abi::handles::BackgroundWorkerHandle,
    ) -> c_int;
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
    pub fn pg_prng_uint64_range(
        state: *mut sift_abi::handles::PgPrngState,
        rmin: u64,
        rmax: u64,
    ) -> u64;
    pub fn dsa_detach(area: *mut PgDsaArea);
    pub fn dsa_get_total_size(area: *mut PgDsaArea) -> usize;
    pub fn initStringInfo(str: *mut sift_abi::handles::StringInfoData);
    pub fn appendBinaryStringInfo(
        str: *mut sift_abi::handles::StringInfoData,
        data: *const c_char,
        datalen: c_int,
    );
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
        check_hook: Option<unsafe extern "C" fn(*mut c_int, *mut *mut GucExtra, c_int) -> bool>,
        assign_hook: Option<unsafe extern "C" fn(c_int, *mut GucExtra)>,
        show_hook: Option<unsafe extern "C" fn() -> *const c_char>,
    );
    pub fn DefineCustomStringVariable(
        name: *const c_char,
        short_desc: *const c_char,
        long_desc: *const c_char,
        value_addr: *mut *mut c_char,
        boot_value: *const c_char,
        context: c_int,
        flags: c_int,
        check_hook: Option<
            unsafe extern "C" fn(*mut *mut c_char, *mut *mut GucExtra, c_int) -> bool,
        >,
        assign_hook: Option<unsafe extern "C" fn(*const c_char, *mut GucExtra)>,
        show_hook: Option<unsafe extern "C" fn() -> *const c_char>,
    );
    pub fn DefineCustomBoolVariable(
        name: *const c_char,
        short_desc: *const c_char,
        long_desc: *const c_char,
        value_addr: *mut bool,
        boot_value: bool,
        context: c_int,
        flags: c_int,
        check_hook: Option<unsafe extern "C" fn(*mut bool, *mut *mut GucExtra, c_int) -> bool>,
        assign_hook: Option<unsafe extern "C" fn(bool, *mut GucExtra)>,
        show_hook: Option<unsafe extern "C" fn() -> *const c_char>,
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
    pub fn standard_ExecutorStart(qd: *mut sift_abi::handles::QueryDesc, eflags: c_int);
    pub fn standard_ExecutorFinish(qd: *mut sift_abi::handles::QueryDesc);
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
    pub fn sigfillset(set: *mut sift_abi::handles::SigSet) -> c_int;
    pub fn sigdelset(set: *mut sift_abi::handles::SigSet, signum: c_int) -> c_int;
    pub fn pthread_sigmask(
        how: c_int,
        set: *const sift_abi::handles::SigSet,
        oldset: *mut sift_abi::handles::SigSet,
    ) -> c_int;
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
    pub fn sift_r3_host_mcxt_chunk_ctx(ptr: *mut u8) -> *mut HostMemCtx;
    pub fn sift_r3_host_read_next_fxid() -> u64;
    pub fn sift_r3_host_recovery_in_progress() -> bool;
    pub fn sift_shm_host_lwlock_acq(lock: *mut LWLock, exclusive: bool);
    pub fn sift_shm_host_lwlock_rel(lock: *mut LWLock);
    pub fn sift_shm_host_spin_lock(lock: *mut u8);
    pub fn sift_shm_host_spin_unlock(lock: *mut u8);
    pub fn sift_shm_host_dsa_addr(area: *mut PgDsaArea, dp: u64) -> *mut u8;
    pub fn sift_shm_host_dsa_alloc_nooom(area: *mut PgDsaArea, bytes: usize) -> u64;
    pub fn sift_shm_host_dsa_alloc_zero_nooom(area: *mut PgDsaArea, bytes: usize) -> u64;
    pub fn sift_shm_host_dsa_free(area: *mut PgDsaArea, dp: u64);
    pub fn sift_shm_host_backoff_no_cfi(spins: *mut u32);
    pub fn sift_par_host_pfree(p: *mut u8);
    pub fn sift_pg_tbl_rel_name(rel: *mut HostRel) -> *const c_char;
    pub fn sift_rs_owned_drop(slot: *mut SiftRsOwned);
    pub fn sift_library_build() -> *const c_char;
    pub fn sift_cf2_rt_spin_init(lock: *mut u8);
    pub fn sift_cf2_rt_spin_acquire(lock: *mut u8);
    pub fn sift_cf2_rt_spin_release(lock: *mut u8);
    pub fn sift_col_delta_part_map_free(source: *mut SiftColDeltaPartMap);
    pub fn sift_crc32c(data: *const u8, len: usize) -> u32;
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
        bas: *mut BufferAccessStrategyData,
        dst: *mut u8,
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
    pub fn sift_pg_raise_status(
        frame: *mut SiftFfiFrame,
        st: SiftStatus,
        err: *const SiftErrBuf,
    ) -> !;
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
    pub static mut CurrentResourceOwner: *mut sift_abi::handles::ResourceOwnerData;
    pub static mut CurrentMemoryContext: *mut HostMemCtx;
    pub static mut TopMemoryContext: *mut HostMemCtx;
    pub static mut MessageContext: *mut HostMemCtx;
    pub fn hash_seq_init(
        st: *mut sift_abi::handles::HashSeqStatus,
        ht: *mut sift_abi::handles::HTAB,
    );
    pub fn hash_seq_search(st: *mut sift_abi::handles::HashSeqStatus) -> *mut c_void;
    pub static mut TopTransactionContext: *mut HostMemCtx;
    pub static mut CacheMemoryContext: *mut HostMemCtx;
    pub static mut InterruptPending: c_int;
    pub static mut InterruptHoldoffCount: u32;
    pub static mut QueryCancelPending: c_int;
    pub static mut QueryCancelHoldoffCount: u32;
    pub static mut ProcDiePending: c_int;
    pub static mut error_context_stack: *mut sift_abi::handles::ErrorContextCallback;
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
    pub fn sift_pg_index_close(arg0: *mut c_void, arg1: i32, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_pg_index_endscan(arg0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_pg_index_rescan(
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub static temp_file_limit: core::ffi::c_int;
    pub fn sift_pg_minimal_slot(
        desc: *mut c_void,
        out: *mut *mut sift_abi::HostSlot,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_pg_relation_close(arg0: *mut c_void, arg1: i32, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub fn sift_pg_xid_precedes(a: u32, b: u32) -> bool;

    // Direct PostgreSQL 17/18/19-portable catalog symbols.
    pub fn get_func_retset(funcid: u32) -> bool;
    pub fn get_base_element_type(typid: u32) -> u32;
    pub fn getBaseTypeAndTypmod(typid: u32, typmod: *mut i32) -> u32;
    pub fn op_in_opfamily(opno: u32, opfamily: u32) -> bool;
    pub fn get_mergejoin_opfamilies(opno: u32) -> *mut sift_pg_sys::List;
    pub fn get_typlen(typid: u32) -> i16;
    pub fn get_typcollation(typid: u32) -> u32;
    pub fn op_strict(opno: u32) -> bool;
    pub fn op_volatile(opno: u32) -> c_char;
    pub fn func_strict(funcid: u32) -> bool;
    pub fn get_rel_tablespace(relid: u32) -> u32;
    pub fn get_rel_persistence(relid: u32) -> c_char;
    pub fn get_attnum(relid: u32, attname: *const c_char) -> i16;
    pub fn get_atttype(relid: u32, attnum: i16) -> u32;
    pub(crate) fn SearchSysCache1(
        cache_id: c_int,
        key1: usize,
    ) -> *mut sift_abi::handles::HeapTupleData;
    pub fn SearchSysCache2(
        cache_id: c_int,
        key1: usize,
        key2: usize,
    ) -> *mut sift_abi::handles::HeapTupleData;
    pub(crate) fn SearchSysCache3(
        cache_id: c_int,
        key1: usize,
        key2: usize,
        key3: usize,
    ) -> *mut sift_abi::handles::HeapTupleData;
    pub(crate) fn ReleaseSysCache(tuple: *mut sift_abi::handles::HeapTupleData);
    pub fn SysCacheGetAttr(
        cache_id: c_int,
        tup: *mut sift_abi::handles::HeapTupleData,
        attribute_number: i16,
        is_null: *mut bool,
    ) -> usize;
    pub fn lookup_type_cache(type_id: u32, flags: c_int) -> *mut u8;

    // Direct PostgreSQL 17/18/19-portable List & Bitmapset symbols.
    pub fn list_copy_deep(oldlist: *const sift_pg_sys::List) -> *mut sift_pg_sys::List;
    pub fn list_free_deep(list: *mut sift_pg_sys::List);
    pub fn list_delete_int(list: *mut sift_pg_sys::List, datum: c_int) -> *mut sift_pg_sys::List;
    pub fn list_delete_oid(list: *mut sift_pg_sys::List, datum: u32) -> *mut sift_pg_sys::List;
    pub fn list_delete_nth_cell(list: *mut sift_pg_sys::List, n: c_int) -> *mut sift_pg_sys::List;
    pub fn list_member_int(list: *const sift_pg_sys::List, datum: c_int) -> bool;
    pub fn list_member_oid(list: *const sift_pg_sys::List, datum: u32) -> bool;
    pub fn list_member_ptr(list: *const sift_pg_sys::List, datum: *const u8) -> bool;
    pub fn list_append_unique_oid(
        list: *mut sift_pg_sys::List,
        datum: u32,
    ) -> *mut sift_pg_sys::List;
    pub fn list_append_unique_int(
        list: *mut sift_pg_sys::List,
        datum: c_int,
    ) -> *mut sift_pg_sys::List;
    pub fn bms_add_members(
        a: *mut sift_pg_sys::Bitmapset,
        b: *const sift_pg_sys::Bitmapset,
    ) -> *mut sift_pg_sys::Bitmapset;
    pub fn bms_del_members(
        a: *mut sift_pg_sys::Bitmapset,
        b: *const sift_pg_sys::Bitmapset,
    ) -> *mut sift_pg_sys::Bitmapset;
    pub fn bms_union(
        a: *const sift_pg_sys::Bitmapset,
        b: *const sift_pg_sys::Bitmapset,
    ) -> *mut sift_pg_sys::Bitmapset;
    pub fn bms_intersect(
        a: *const sift_pg_sys::Bitmapset,
        b: *const sift_pg_sys::Bitmapset,
    ) -> *mut sift_pg_sys::Bitmapset;
    pub fn bms_difference(
        a: *const sift_pg_sys::Bitmapset,
        b: *const sift_pg_sys::Bitmapset,
    ) -> *mut sift_pg_sys::Bitmapset;
    pub fn bms_num_members(a: *const sift_pg_sys::Bitmapset) -> c_int;
    pub fn bms_make_singleton(x: c_int) -> *mut sift_pg_sys::Bitmapset;
    pub fn bms_get_singleton_member(a: *const sift_pg_sys::Bitmapset, member: *mut c_int) -> bool;

    // Direct PostgreSQL 17/18/19-portable AST & Optimizer symbols.
    pub fn contain_mutable_functions(clause: *mut sift_pg_sys::Node) -> bool;
    pub fn contain_nonstrict_functions(clause: *mut sift_pg_sys::Node) -> bool;
    pub fn contain_vars_of_level(node: *mut sift_pg_sys::Node, levelsup: c_int) -> bool;
    pub fn expression_tree_walker_impl(
        node: *mut sift_pg_sys::Node,
        walker: unsafe extern "C" fn(*mut sift_pg_sys::Node, *mut u8) -> bool,
        context: *mut u8,
    ) -> bool;
    pub fn expression_tree_mutator_impl(
        node: *mut sift_pg_sys::Node,
        mutator: unsafe extern "C" fn(*mut sift_pg_sys::Node, *mut u8) -> *mut sift_pg_sys::Node,
        context: *mut u8,
    ) -> *mut sift_pg_sys::Node;
    pub fn query_tree_walker_impl(
        query: *mut sift_pg_sys::Query,
        walker: unsafe extern "C" fn(*mut sift_pg_sys::Node, *mut u8) -> bool,
        context: *mut u8,
        flags: c_int,
    ) -> bool;
    pub fn query_tree_mutator_impl(
        query: *mut sift_pg_sys::Query,
        mutator: unsafe extern "C" fn(*mut sift_pg_sys::Node, *mut u8) -> *mut sift_pg_sys::Node,
        context: *mut u8,
        flags: c_int,
    ) -> *mut sift_pg_sys::Query;
    pub fn eval_const_expressions(
        root: *mut sift_pg_sys::PlannerInfo,
        node: *mut sift_pg_sys::Node,
    ) -> *mut sift_pg_sys::Node;
    pub fn makeBoolExpr(
        boolop: c_int,
        args: *mut sift_pg_sys::List,
        location: c_int,
    ) -> *mut sift_pg_sys::Expr;
    pub fn makeRelabelType(
        arg: *mut sift_pg_sys::Expr,
        rtype: u32,
        rtypmod: i32,
        rcollid: u32,
        rformat: c_int,
    ) -> *mut sift_pg_sys::RelabelType;
    pub fn make_andclause(andclauses: *mut sift_pg_sys::List) -> *mut sift_pg_sys::Expr;
    pub fn make_orclause(orclauses: *mut sift_pg_sys::List) -> *mut sift_pg_sys::Expr;
    pub fn make_notclause(notclause: *mut sift_pg_sys::Expr) -> *mut sift_pg_sys::Expr;
    pub fn make_pathtarget_from_tlist(
        tlist: *mut sift_pg_sys::List,
    ) -> *mut sift_pg_sys::PathTarget;
    pub fn copy_pathtarget(src: *mut sift_pg_sys::PathTarget) -> *mut sift_pg_sys::PathTarget;
    pub fn add_new_columns_to_pathtarget(
        target: *mut sift_pg_sys::PathTarget,
        exprs: *mut sift_pg_sys::List,
    );
    pub fn find_base_rel(
        root: *mut sift_pg_sys::PlannerInfo,
        relid: c_int,
    ) -> *mut sift_pg_sys::RelOptInfo;
    pub fn find_join_rel(
        root: *mut sift_pg_sys::PlannerInfo,
        relids: *mut sift_pg_sys::Bitmapset,
    ) -> *mut sift_pg_sys::RelOptInfo;

    // Direct PostgreSQL 17/18/19-portable Buffer, Page, WAL, Executor & Utility symbols.
    pub fn ReadBuffer(reln: *mut sift_pg_sys::RelationData, block_num: u32) -> c_int;
    pub fn ReadBufferExtended(
        reln: *mut sift_pg_sys::RelationData,
        fork_num: c_int,
        block_num: u32,
        mode: c_int,
        strategy: *mut BufferAccessStrategyData,
    ) -> c_int;
    pub fn ConditionalLockBuffer(buffer: c_int) -> bool;
    pub fn BufferGetTag(
        buffer: c_int,
        rlocator: *mut CRelFileLocator,
        forknum: *mut c_int,
        blknum: *mut u32,
    );
    pub fn PageInit(page: *mut u8, page_size: usize, special_size: usize);
    pub fn PageGetFreeSpace(page: *const u8) -> usize;
    pub fn XLogBeginInsert();
    pub fn XLogRegisterBuffer(block_id: u8, buffer: c_int, flags: u8);
    pub fn XLogRegisterData(data: *mut u8, len: u32);
    pub fn XLogRegisterBufData(block_id: u8, data: *mut u8, len: u32);
    pub fn XLogInsert(rmid: u8, info: u8) -> u64;
    pub fn XLogSetRecordFlags(flags: u8);
    pub fn check_stack_depth();
    pub fn ExecStoreHeapTuple(
        tuple: *mut sift_abi::handles::HeapTupleData,
        slot: *mut sift_pg_sys::TupleTableSlot,
        should_free: bool,
    ) -> *mut sift_pg_sys::TupleTableSlot;
    pub(crate) fn slot_getsomeattrs_int(slot: *mut sift_pg_sys::TupleTableSlot, attnum: c_int);
    pub fn pg_detoast_datum_copy(
        datum: *mut sift_abi::handles::Varlena,
    ) -> *mut sift_abi::handles::Varlena;
    pub fn pg_detoast_datum_slice(
        datum: *mut sift_abi::handles::Varlena,
        first: i32,
        count: i32,
    ) -> *mut sift_abi::handles::Varlena;
    pub fn datumIsEqual(value1: usize, value2: usize, typ_by_val: bool, typ_len: c_int) -> bool;
    pub fn OidFunctionCall1Coll(function_id: u32, collation: u32, arg1: usize) -> usize;
    pub fn OidFunctionCall2Coll(
        function_id: u32,
        collation: u32,
        arg1: usize,
        arg2: usize,
    ) -> usize;
    pub fn index_getnext_tid(
        scan: *mut sift_pg_sys::IndexScanDescData,
        direction: c_int,
    ) -> *mut u8;
    pub fn systable_beginscan(
        heap_relation: *mut sift_pg_sys::RelationData,
        index_id: u32,
        index_ok: bool,
        snapshot: *mut sift_pg_sys::SnapshotData,
        nkeys: c_int,
        keys: *mut sift_pg_sys::ScanKeyData,
    ) -> *mut sift_abi::handles::SysScanDescData;
    pub fn systable_getnext(
        sysscan: *mut sift_abi::handles::SysScanDescData,
    ) -> *mut sift_abi::handles::HeapTupleData;
    pub fn systable_endscan(sysscan: *mut sift_abi::handles::SysScanDescData);
    pub fn CacheInvalidateRelcache(rel: *mut sift_abi::HostRel);
    pub fn LockRelationOid(relid: u32, lockmode: c_int);
    pub fn RelationGetIndexList(rel: *mut sift_abi::HostRel) -> *mut sift_abi::PgList;
    pub fn construct_array(
        elems: *mut usize,
        nelems: c_int,
        elmtype: u32,
        elmlen: c_int,
        elmbyval: bool,
        elmalign: c_char,
    ) -> *mut sift_abi::handles::ArrayType;
    pub fn construct_array_builtin(elems: *mut usize, nelems: c_int, elmtype: u32) -> *mut u8;
    pub fn find_inheritance_children(parentrelid: u32, lockmode: c_int) -> *mut sift_abi::PgList;
    pub fn get_relname_relid(relname: *const c_char, relnamespace: u32) -> u32;
    pub fn try_table_open(relid: u32, lockmode: c_int) -> *mut sift_abi::HostRel;
    pub fn tbm_add_tuples(
        tbm: *mut sift_abi::handles::TIDBitmap,
        tids: *const sift_abi::ffi::CItemPointerData,
        ntids: c_int,
        recheck: bool,
    );
}
