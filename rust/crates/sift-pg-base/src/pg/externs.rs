pub use super::owned::sift_rs_owned_drop;
pub use super::shmem::sift_shm_host_lwlock_acq;
pub use crate::abi::externs::{MemoryContextDelete, sift_host_alloc_huge, sift_host_current_mcxt};
#[cfg(all(target_os = "linux", target_env = "gnu"))]
use crate::abi::pg_types::CMallinfo2;
use crate::abi::pg_types::{CRusage, PgExitCb, PgSubXactCb, PgSyscacheCb, PgXactCb};
pub use crate::c::{buffile_read_bytes, buffile_write_bytes};
use core::ffi::{c_char, c_int, c_long, c_void};
use sift_abi::handles::SiftFfiFrame;
use sift_abi::{HostMemCtx, HostRel, HostSnap, PgBitmapset, PgDsaArea, SiftErrBuf, SiftStatus};
use sift_pg_sys::pg::pg_usleep as pg_usleep_raw;
pub use sift_pg_sys::pg::{
    BarrierAttach, BarrierDetach, BarrierInit, BufferGetBlockNumber, ConditionVariableBroadcast, ConditionVariableInit,
    ConditionVariablePrepareToSleep, GetCurrentCommandId, LWLockInitialize, LockHeldByMe, LockRelease,
    RecoveryInProgress, TerminateBackgroundWorker, TransactionIdDidCommit, TransactionIdIsInProgress,
    get_op_opfamily_strategy, hash_bytes, hash_destroy, heap_free_minimal_tuple, initStringInfo, pgBufferUsage,
    pgWalUsage, standard_ExecutorFinish, standard_ExecutorStart,
};
use sift_pg_sys::pg::{BufferAccessStrategyData, LWLock, slock_t};
/// The signal of a termination request.
pub const SIGTERM: c_int = 15;
pub use sift_pg_sys::pg::{
    IsUnderPostmaster, MaxConnections, MyDatabaseId, MyProcPid, MyStartTimestamp, ParallelWorkerNumber,
    autovacuum_work_mem, io_combine_limit, maintenance_work_mem, work_mem,
};
unsafe extern "C" {
    pub fn MemoryContextReset(cx: *mut HostMemCtx);
    pub fn MemoryContextSetParent(cx: *mut HostMemCtx, new_parent: *mut HostMemCtx);
    pub fn MemoryContextRegisterResetCallback(cx: *mut HostMemCtx, cb: *mut sift_pg_sys::pg::MemoryContextCallback);
    pub fn MemoryContextAllocExtended(cx: *mut HostMemCtx, size: usize, flags: c_int) -> *mut u8;
    pub fn MemoryContextMemAllocated(cx: *mut HostMemCtx, recurse: bool) -> usize;
    pub fn MemoryContextStrdup(cx: *mut HostMemCtx, s: *const c_char) -> *mut c_char;
    pub fn pfree(ptr: *mut u8);
    pub fn FreeErrorData(edata: *mut sift_abi::PgErrorData);
    pub fn FreeExecutorState(estate: *mut sift_abi::PgExecutorState);
    pub fn bms_is_subset(a: *const PgBitmapset, b: *const PgBitmapset) -> bool;
    pub fn bms_is_member(x: c_int, a: *const PgBitmapset) -> bool;
    pub fn bms_free(a: *mut PgBitmapset);
    pub fn BufFileClose(file: *mut sift_abi::HostBufFile);
    pub fn sift_in_vacuum() -> bool;
    pub(crate) fn sift_progress_requests(count: u64);
    pub(crate) fn sift_progress_page();
    pub(crate) fn sift_f2_pace_pages(npages: u64);
    pub fn read_stream_end(stream: *mut sift_abi::HostReadStream);
    pub fn try_relation_open(relid: u32, lockmode: c_int) -> *mut HostRel;
    pub fn relation_close(rel: *mut HostRel, lockmode: c_int);
    pub fn table_close(rel: *mut HostRel, lockmode: c_int);
    pub fn index_close(rel: *mut HostRel, lockmode: c_int);
    pub fn RelationClose(rel: *mut HostRel);
    pub fn LWLockConditionalAcquire(lock: *mut LWLock, mode: c_int) -> bool;
    pub fn UnlockPage(rel: *mut HostRel, blkno: u32, lockmode: c_int);
    pub fn ConditionalLockPage(rel: *mut HostRel, blkno: u32, lockmode: c_int) -> bool;
    pub fn UnlockRelationForExtension(rel: *mut HostRel, lockmode: c_int);
    pub fn WaitForBackgroundWorkerShutdown(handle: *mut sift_pg_sys::pg::BackgroundWorkerHandle) -> c_int;
    pub fn pgstat_get_wait_event(wait_event_info: u32) -> *const c_char;
    pub fn pgstat_report_activity(state: c_int, cmd_str: *const c_char);
    pub fn UnlockRelation(rel: *mut HostRel, lockmode: c_int);
    pub fn UnregisterSnapshot(snap: *mut HostSnap);
    pub fn ReadNextFullTransactionId() -> u64;
    pub fn list_free(list: *mut sift_abi::PgList);
    pub fn qsort(
        base: *mut c_void,
        nmemb: usize,
        size: usize,
        compar: unsafe extern "C" fn(*const c_void, *const c_void) -> c_int,
    );
    pub fn get_database_name(dbid: u32) -> *mut c_char;
    pub fn CacheRegisterSyscacheCallback(cacheid: c_int, func: PgSyscacheCb, arg: usize);
    pub fn pg_prng_uint64_range(state: *mut sift_abi::handles::PgPrngState, rmin: u64, rmax: u64) -> u64;
    pub fn dsa_detach(area: *mut PgDsaArea);
    pub fn dsa_get_total_size(area: *mut PgDsaArea) -> usize;
    pub fn appendBinaryStringInfo(str: *mut sift_pg_sys::pg::StringInfoData, data: *const c_char, datalen: c_int);
    pub fn SetConfigOption(name: *const c_char, value: *const c_char, context: c_int, source: c_int);
    pub fn RegisterXactCallback(callback: PgXactCb, arg: *mut c_void);
    pub fn RegisterSubXactCallback(callback: PgSubXactCb, arg: *mut c_void);
    pub fn on_proc_exit(function: PgExitCb, arg: usize);
    pub fn before_shmem_exit(function: PgExitCb, arg: usize);
    pub fn XidInMVCCSnapshot(xid: u32, snapshot: *mut HostSnap) -> bool;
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
    pub fn sift_r3_host_mcxt_chunk_ctx(ptr: *const u8) -> *mut HostMemCtx;
    pub fn sift_r3_host_read_next_fxid() -> u64;
    pub fn sift_r3_host_recovery_in_progress() -> bool;
    pub fn sift_shm_host_spin_lock(lock: *mut slock_t);
    pub fn sift_shm_host_spin_unlock(lock: *mut slock_t);
    pub fn sift_shm_host_backoff_no_cfi(spins: *mut u32);
    pub fn sift_par_host_pfree(p: *mut u8);
    pub fn sift_pg_tbl_rel_name(rel: *mut HostRel) -> *const c_char;
    pub fn sift_library_build() -> *const c_char;
}

#[inline]
pub unsafe fn sift_cf2_rt_spin_init(lock: *mut slock_t) {
    // SAFETY: `lock` points to a valid `slock_t` (1-byte spinlock on x86_64/aarch64).
    unsafe { (*lock.cast::<core::sync::atomic::AtomicU8>()).store(0, core::sync::atomic::Ordering::Release) };
}
#[inline]
pub unsafe fn sift_cf2_rt_spin_acquire(lock: *mut u8) {
    // SAFETY: `lock` points to an initialized `slock_t`.
    let atom = unsafe { &*lock.cast::<core::sync::atomic::AtomicU8>() };
    while atom.swap(1, core::sync::atomic::Ordering::Acquire) != 0 {
        while atom.load(core::sync::atomic::Ordering::Relaxed) != 0 {
            core::hint::spin_loop();
        }
    }
}
#[inline]
pub unsafe fn sift_cf2_rt_spin_release(lock: *mut u8) {
    // SAFETY: `lock` is held by this backend.
    unsafe { (*lock.cast::<core::sync::atomic::AtomicU8>()).store(0, core::sync::atomic::Ordering::Release) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_crc32c(data: *const u8, len: usize) -> u32 {
    // SAFETY: caller provides `len` readable bytes at `data` (or null with len == 0).
    sift_f2_wire::page::crc32c(unsafe { crate::guard::opt_slice(data, len) })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_scanned_here(rel: *mut HostRel) -> bool {
    // SAFETY: `rel` is an open PostgreSQL `Relation`.
    unsafe { (*rel.cast::<sift_pg_sys::pg::RelationData>()).rd_refcnt > 1 }
}

unsafe extern "C" {
    pub fn sift_syscache_register(cacheid: c_int, cb: unsafe extern "C" fn(usize, c_int, u32), arg: usize);
    pub fn sift_f2agg_mcxt_create(
        parent: *mut HostMemCtx,
        name: *const c_char,
        err: *mut SiftErrBuf,
    ) -> *mut HostMemCtx;
    pub fn sift_f2e_pg_collation_ascii_lower(collid: u32, err: *mut SiftErrBuf) -> bool;
    pub fn sift_f2e_pg_collation_deterministic(collid: u32, err: *mut SiftErrBuf) -> bool;
    pub fn sift_f2e_pg_varlena_bytes(p: *const c_char, len_out: *mut u32) -> *const c_char;
    #[link_name = "sift_pg_try_call"]
    pub fn sift_host_try_thunk(
        thunk: crate::callback::HostCallback,
        arg: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_manifest_new_gen(rel: *mut HostRel, n: u32) -> u64;
    pub fn sift_catalog() -> *const crate::abi::sift_types::CSiftCatalog;
    pub fn sift_add_path(rel: *mut sift_pg_sys::pg::RelOptInfo, path: *mut sift_pg_sys::pg::Path);
    pub fn sift_catalog_write_ok() -> bool;
    pub fn sift_pg_raise_status(frame: *mut SiftFfiFrame, st: SiftStatus, err: *const SiftErrBuf) -> !;
    pub fn sift_shm_first(name: *const c_char, reason: *const c_char) -> bool;
    pub fn sift_scope_am_options(index: *mut HostRel, options: *mut c_void);
    pub fn sift_xid_unassignable() -> bool;
    pub static sift_dead_rewrite_pct: c_int;
    pub static sift_format_version: c_int;
    pub static sift_format_write_ceiling: c_int;
    pub static mut CurrentResourceOwner: *mut sift_pg_sys::pg::ResourceOwnerData;
    pub static mut CurrentMemoryContext: *mut HostMemCtx;
    pub static mut TopMemoryContext: *mut HostMemCtx;
    pub static mut MessageContext: *mut HostMemCtx;
    pub fn hash_seq_init(st: *mut sift_abi::handles::HashSeqStatus, ht: *mut sift_pg_sys::pg::HTAB);
    pub fn hash_seq_search(st: *mut sift_abi::handles::HashSeqStatus) -> *mut c_void;
    pub static mut TopTransactionContext: *mut HostMemCtx;
    pub static mut CacheMemoryContext: *mut HostMemCtx;
    pub static mut error_context_stack: *mut sift_pg_sys::pg::ErrorContextCallback;
    pub static mut pg_global_prng_state: [u64; 2];
    pub static mut sift_maint_ring: *mut BufferAccessStrategyData;
}
#[cfg(feature = "host-pg")]
static SIFT_TBL_ROUTINE_PTR: core::sync::atomic::AtomicPtr<sift_pg_sys::pg::TableAmRoutine> =
    core::sync::atomic::AtomicPtr::new(core::ptr::null_mut());
#[cfg(feature = "host-pg")]
pub fn register_tbl_routine(routine: *const sift_pg_sys::pg::TableAmRoutine) {
    SIFT_TBL_ROUTINE_PTR.store(routine.cast_mut(), core::sync::atomic::Ordering::Relaxed);
}
#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_is_table(rel: *mut HostRel) -> bool {
    let routine = SIFT_TBL_ROUTINE_PTR.load(core::sync::atomic::Ordering::Relaxed);
    !rel.is_null()
        && !routine.is_null()
        && unsafe { (*rel.cast::<sift_pg_sys::pg::RelationData>()).rd_tableam == routine }
}
#[cfg(not(feature = "host-pg"))]
pub unsafe extern "C" fn sift_tbl_is_table(_rel: *mut HostRel) -> bool {
    false
}
#[cfg(feature = "host-pg")]
pub fn sift_pg_table_routine_ptr() -> *const sift_pg_sys::pg::TableAmRoutine {
    SIFT_TBL_ROUTINE_PTR.load(core::sync::atomic::Ordering::Relaxed)
}
#[cfg(feature = "testing")]
std::thread_local! {
    pub static SLEEP_COUNT: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
}
pub fn pg_usleep(microsec: c_long) {
    #[cfg(feature = "testing")]
    SLEEP_COUNT.set(SLEEP_COUNT.get() + 1);
    unsafe { pg_usleep_raw(microsec) }
}
pub use sift_pg_sys::pg::temp_file_limit;
pub use sift_pg_sys::pg::{
    ReadBuffer, XLogBeginInsert, XLogInsert, XLogRegisterBuffer, XLogSetRecordFlags, bms_add_members, bms_del_members,
    bms_difference, bms_get_singleton_member, bms_intersect, bms_make_singleton, bms_num_members,
    contain_mutable_functions, contain_nonstrict_functions, contain_vars_of_level, copy_pathtarget,
    eval_const_expressions, find_base_rel, find_join_rel, get_atttype, get_base_element_type, get_func_retset,
    get_mergejoin_opfamilies, list_append_unique_oid, list_delete_nth_cell, list_delete_oid, list_free_deep,
    list_member_int, list_member_oid, make_andclause, make_notclause, make_orclause, make_pathtarget_from_tlist,
    systable_beginscan, systable_endscan, systable_getnext,
};
pub(crate) use sift_pg_sys::pg::{ReleaseSysCache, slot_getsomeattrs_int};
#[inline]
pub unsafe fn sift_pg_is_parallel_worker() -> bool {
    unsafe { ParallelWorkerNumber >= 0 }
}
#[inline]
pub unsafe fn sift_pg_tranche_new(name: *const c_char) -> c_int {
    unsafe { sift_pg_sys::version::tranche_new(name) }
}
#[inline]
pub unsafe fn sift_pg_tranche_register(tranche: c_int, name: *const c_char) {
    unsafe { sift_pg_sys::version::tranche_register(tranche, name) }
}
#[inline]
pub fn check_interrupts() -> Result<(), sift_host::SiftError> {
    if unsafe { (&raw const sift_pg_sys::pg::InterruptPending).read_volatile() } != 0 {
        super::guard(|| unsafe { sift_pg_sys::pg::ProcessInterrupts() })?;
    }
    Ok(())
}
#[inline]
pub unsafe fn check_interrupts_eb(err: *mut SiftErrBuf) -> SiftStatus {
    if unsafe { (&raw const sift_pg_sys::pg::InterruptPending).read_volatile() } != 0 {
        return unsafe { super::pg_try_eb(err, || sift_pg_sys::pg::ProcessInterrupts()) };
    }
    SiftStatus::Ok
}
unsafe extern "C" {
    // Direct PostgreSQL 17/18/19-portable catalog symbols.
    pub fn get_rel_tablespace(relid: u32) -> u32;
    pub fn SearchSysCache2(cache_id: c_int, key1: usize, key2: usize) -> *mut sift_pg_sys::pg::HeapTupleData;
    pub(crate) fn SearchSysCache3(
        cache_id: c_int,
        key1: usize,
        key2: usize,
        key3: usize,
    ) -> *mut sift_pg_sys::pg::HeapTupleData;
    pub fn SysCacheGetAttr(
        cache_id: c_int,
        tup: *mut sift_pg_sys::pg::HeapTupleData,
        attribute_number: i16,
        is_null: *mut bool,
    ) -> usize;
    pub fn lookup_type_cache(type_id: u32, flags: c_int) -> *mut u8;

    // Direct PostgreSQL 17/18/19-portable List & Bitmapset symbols.
    pub fn list_member_ptr(list: *const sift_pg_sys::List, datum: *const u8) -> bool;
    pub fn bms_union(a: *const sift_pg_sys::Bitmapset, b: *const sift_pg_sys::Bitmapset)
    -> *mut sift_pg_sys::Bitmapset;

    // Direct PostgreSQL 17/18/19-portable AST & Optimizer symbols.
    pub fn expression_tree_walker_impl(
        node: *mut sift_pg_sys::Node,
        walker: unsafe extern "C" fn(*mut sift_pg_sys::Node, *mut u8) -> bool,
        context: *mut u8,
    ) -> bool;
    pub fn query_tree_walker_impl(
        query: *mut sift_pg_sys::Query,
        walker: unsafe extern "C" fn(*mut sift_pg_sys::Node, *mut u8) -> bool,
        context: *mut u8,
        flags: c_int,
    ) -> bool;
    pub fn makeBoolExpr(boolop: c_int, args: *mut sift_pg_sys::List, location: c_int) -> *mut sift_pg_sys::Expr;
    pub fn makeRelabelType(
        arg: *mut sift_pg_sys::Expr,
        rtype: u32,
        rtypmod: i32,
        rcollid: u32,
        rformat: c_int,
    ) -> *mut sift_pg_sys::RelabelType;

    // Direct PostgreSQL 17/18/19-portable Buffer, Page, WAL, Executor & Utility symbols.
    pub fn ReadBufferExtended(
        reln: *mut sift_pg_sys::RelationData,
        fork_num: c_int,
        block_num: u32,
        mode: c_int,
        strategy: *mut BufferAccessStrategyData,
    ) -> c_int;
    pub fn PageInit(page: *mut u8, page_size: usize, special_size: usize);
    pub fn PageGetFreeSpace(page: *const u8) -> usize;
    pub fn XLogRegisterData(data: *mut u8, len: u32);
    pub fn XLogRegisterBufData(block_id: u8, data: *mut u8, len: u32);
    pub fn datumIsEqual(value1: usize, value2: usize, typ_by_val: bool, typ_len: c_int) -> bool;
    pub fn OidFunctionCall1Coll(function_id: u32, collation: u32, arg1: usize) -> usize;
    pub fn OidFunctionCall2Coll(function_id: u32, collation: u32, arg1: usize, arg2: usize) -> usize;
    pub fn CacheInvalidateRelcache(rel: *mut sift_abi::HostRel);
    pub fn RelationGetIndexList(rel: *mut sift_abi::HostRel) -> *mut sift_abi::PgList;
    pub fn construct_array(
        elems: *mut usize,
        nelems: c_int,
        elmtype: u32,
        elmlen: c_int,
        elmbyval: bool,
        elmalign: c_char,
    ) -> *mut sift_pg_sys::pg::ArrayType;
    pub fn construct_array_builtin(elems: *mut usize, nelems: c_int, elmtype: u32) -> *mut u8;
    pub fn find_inheritance_children(parentrelid: u32, lockmode: c_int) -> *mut sift_abi::PgList;
    pub fn try_table_open(relid: u32, lockmode: c_int) -> *mut sift_abi::HostRel;
    pub fn tbm_add_tuples(
        tbm: *mut sift_pg_sys::pg::TIDBitmap,
        tids: *const sift_abi::ffi::CItemPointerData,
        ntids: c_int,
        recheck: bool,
    );
}

#[inline]
pub fn sift_f2_inval_hits(relhash: u32, hashvalue: u32) -> bool {
    hashvalue == 0 || relhash == hashvalue
}

std::thread_local! {
    static F2_INVALIDATORS: core::cell::RefCell<Vec<unsafe extern "C" fn(u32)>> =
        const { core::cell::RefCell::new(Vec::new()) };
}

unsafe extern "C" fn f2_relation_invalidated(_a: usize, _c: c_int, hv: u32) {
    let mut snap = [None; 16];
    let n = F2_INVALIDATORS.with(|list| {
        let v = list.borrow();
        let n = v.len().min(16);
        for (dst, &src) in snap[..n].iter_mut().zip(v.iter()) {
            *dst = Some(src);
        }
        n
    });
    for cb in snap[..n].iter().flatten() {
        unsafe { cb(hv) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_f2_invalidator_register(cb: unsafe extern "C" fn(u32)) {
    let need_register = F2_INVALIDATORS.with(|list| {
        let mut v = list.borrow_mut();
        if v.iter().any(|&f| f as usize == cb as usize) {
            return Ok(false);
        }
        if v.len() >= 16 {
            return Err(());
        }
        let first = v.is_empty();
        v.push(cb);
        Ok(first)
    });
    match need_register {
        Ok(true) => unsafe {
            sift_syscache_register(sift_pg_sys::pg::SysCacheIdentifier::RELOID.0 as c_int, f2_relation_invalidated, 0);
        },
        Ok(false) => {}
        Err(()) => super::error::pg_ereport(
            sift_pg_sys::pg::ERROR,
            sift_host::SqlState(sift_host::pg_consts::ERRCODE_INTERNAL_ERROR as c_int),
            "more than 16 Format 2.0 cache invalidators",
            None,
        ),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_f2_rel_hash(rel: *mut HostRel) -> u32 {
    unsafe {
        let relid = sift_pg_sys::pg::RelationGetRelid(rel.cast());
        sift_pg_sys::pg::GetSysCacheHashValue(
            sift_pg_sys::pg::SysCacheIdentifier::RELOID,
            sift_pg_sys::pg::ObjectIdGetDatum(relid),
            0,
            0,
            0,
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_f2_invalidate_now(rel: *mut HostRel) {
    unsafe {
        let hv = sift_f2_rel_hash(rel);
        let reloid = sift_pg_sys::pg::SysCacheIdentifier::RELOID.0 as c_int;
        f2_relation_invalidated(0, reloid, hv);
        sift_pg_sys::pg::send_catcache_inval(reloid as i8, MyDatabaseId, hv);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_f2_bare_datum_of(
    typid: u32,
    bytes: *const c_char,
    len: u32,
    cx: *mut HostMemCtx,
) -> usize {
    use sift_pg_sys::pg::{SET_VARSIZE, SET_VARSIZE_SHORT, VARATT_SHORT_MAX, VARDATA, VARDATA_SHORT, VARHDRSZ};
    const NAMEOID: u32 = 19;
    const NAMEDATALEN: usize = 64;
    let n = len as usize;
    unsafe {
        if typid == NAMEOID {
            let nm = super::server::MemoryContextAllocZero(cx, NAMEDATALEN);
            if n > 0 {
                core::ptr::copy_nonoverlapping(bytes.cast::<u8>(), nm, n.min(NAMEDATALEN - 1));
            }
            return nm as usize;
        }
        let short = n < VARATT_SHORT_MAX;
        let hdr = VARHDRSZ as usize;
        let v = super::server::MemoryContextAlloc(cx, n + if short { 1 } else { hdr }).cast::<c_void>();
        if short {
            SET_VARSIZE_SHORT(v, n + 1);
            if n > 0 {
                core::ptr::copy_nonoverlapping(bytes.cast::<u8>(), VARDATA_SHORT(v), n);
            }
        } else {
            SET_VARSIZE(v, n + hdr);
            core::ptr::copy_nonoverlapping(bytes.cast::<u8>(), VARDATA(v), n);
        }
        v as usize
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_f2_bare_datum(
    att: *const sift_pg_sys::pg::FormData_pg_attribute,
    bytes: *const c_char,
    len: u32,
    cx: *mut HostMemCtx,
) -> usize {
    unsafe { sift_f2_bare_datum_of((*att).atttypid, bytes, len, cx) }
}

#[cfg(feature = "testing")]
pub use super::phase_test::{
    sift_test_hold_try, sift_test_phase_wait, sift_test_phase_wait_id, test_phase_wait, test_phase_wait_id,
};
