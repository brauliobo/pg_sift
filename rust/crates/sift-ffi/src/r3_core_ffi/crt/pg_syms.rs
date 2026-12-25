//! Direct PostgreSQL-exported symbols, untouched C-module symbols, and
//! C-compatible layout definitions used by the `crt` leaf dispatchers.

use core::ffi::{c_char, c_int, c_long, c_void};
use core::sync::atomic::AtomicU64;

use sift_abi::ffi::CRelFileLocator;

// ---- PG GUC / Xact / ObjectAccess / BackendType constants (PG 18) ----
pub(crate) const PGC_SIGHUP: c_int = 2;
pub(crate) const PGC_SUSET: c_int = 5;
pub(crate) const PGC_USERSET: c_int = 6;
pub(crate) const PGC_S_OVERRIDE: c_int = 10;
pub(crate) const GUC_UNIT_KB: c_int = 0x0100_0000;
pub(crate) const GUC_UNIT_MS: c_int = 0x1000_0000;
pub(crate) const GUC_NO_SHOW_ALL: c_int = 0x0004;
pub(crate) const GUC_NOT_IN_SAMPLE: c_int = 0x0080;
pub(crate) const GUC_NO_RESET: c_int = 0x0008;
pub(crate) const GUC_NO_RESET_ALL: c_int = 0x0010;
pub(crate) const GUC_DISALLOW_IN_FILE: c_int = 0x0100;
pub(crate) const GUC_DISALLOW_IN_AUTO_FILE: c_int = 0x2000;
pub(crate) const MAX_KILOBYTES: c_int = i32::MAX;

pub(crate) const XACT_EVENT_COMMIT: c_int = 0;
pub(crate) const XACT_EVENT_PARALLEL_COMMIT: c_int = 1;
pub(crate) const XACT_EVENT_ABORT: c_int = 2;
pub(crate) const XACT_EVENT_PARALLEL_ABORT: c_int = 3;
pub(crate) const XACT_EVENT_PREPARE: c_int = 4;
pub(crate) const XACT_EVENT_PRE_COMMIT: c_int = 5;
pub(crate) const XACT_EVENT_PRE_PREPARE: c_int = 7;

pub(crate) const SUBXACT_EVENT_COMMIT_SUB: c_int = 1;
pub(crate) const SUBXACT_EVENT_ABORT_SUB: c_int = 2;

pub(crate) const OAT_POST_CREATE: c_int = 0;
pub(crate) const OAT_DROP: c_int = 1;
pub(crate) const OAT_POST_ALTER: c_int = 2;

pub(crate) const B_BACKEND: c_int = 1;
pub(crate) const B_AUTOVAC_WORKER: c_int = 4;
pub(crate) const RELATION_RELATION_ID: u32 = 1259;
pub(crate) const INDEX_RELATION_ID: u32 = 2610;
pub(crate) const BTREE_AM_OID: u32 = 403;
pub(crate) const INT8ARRAYOID: u32 = 1016;
pub(crate) const SPI_OK_SELECT: c_int = 5;
pub(crate) const ACCESS_SHARE_LOCK: c_int = 1;
pub(crate) const SHARE_LOCK: c_int = 5;
pub(crate) const EXCLUSIVE_LOCK: c_int = 7;
pub(crate) const SHARE_UPDATE_EXCLUSIVE_LOCK: c_int = 4;
pub(crate) const ROW_EXCLUSIVE_LOCK: c_int = 3;
pub(crate) const ACCESS_EXCLUSIVE_LOCK: c_int = 8;
pub(crate) const NO_LOCK: c_int = 0;
pub(crate) const BUFFER_LOCK_UNLOCK: c_int = 0;
pub(crate) const BUFFER_LOCK_SHARE: c_int = 1;
pub(crate) const BUFFER_LOCK_EXCLUSIVE: c_int = 2;
pub(crate) use sift_abi::ffi::CSiftExtent;
pub(crate) use sift_abi::pg::INVALID_BUFFER;
pub(crate) const DEPENDENCY_NORMAL: c_char = b'n' as c_char;
pub(crate) const PERFORM_DELETION_CONCURRENTLY: c_int = 0x02;
pub(crate) const SIFT_MAINT_MAX_WORKERS: c_int = 256;
pub(crate) const SIFT_BGW_BUILD_OFFSET: usize = 112;
pub(crate) const SIFT_DSM_CODE_ID_BYTES: usize = 16;
pub(crate) const SIFT_CHECK_WHOLE: u64 = u64::MAX;

// ---- C-ABI structs matching PG / Sift headers ----
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftCatalog {
    pub am: u32,
    pub col_am: u32,
    pub proj_am: u32,
    pub preagg_am: u32,
    pub scope_am: u32,
    pub tbl_am: u32,
    pub match_op: u32,
    pub match_func: u32,
    pub match_idx_func: u32,
    pub score_func: u32,
    pub max_score_func: u32,
    pub json_build_object_func: u32,
}

pub(crate) type ExecStartHook = unsafe extern "C" fn(*mut c_void, c_int);
pub(crate) type ExecFinishHook = unsafe extern "C" fn(*mut c_void);
pub(crate) type RelInfoHook = unsafe extern "C" fn(*mut c_void, u32, bool, *mut c_void);
pub(crate) type ExplainPerPlanHook = unsafe extern "C" fn(
    *mut c_void,
    *mut c_void,
    *mut c_void,
    *const c_char,
    *mut c_void,
    *mut c_void,
);
pub(crate) type ExplainPerNodeHook =
    unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_char, *const c_char, *mut c_void);
pub(crate) type ObjectAccessHook = unsafe extern "C" fn(c_int, u32, u32, c_int, *mut c_void);

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CR3Hooks {
    pub planner: *mut c_void,
    pub rel_info: Option<RelInfoHook>,
    pub rel_paths: *mut c_void,
    pub join_paths: *mut c_void,
    pub upper_paths: *mut c_void,
    pub start: Option<ExecStartHook>,
    pub run: *mut c_void,
    pub finish: Option<ExecFinishHook>,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftMaintOptions {
    pub vl_len: i32,
    pub enabled: bool,
    pub delay: c_int,
    pub wal_rate: c_int,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftAnalyzerConfig {
    pub case_fold: bool,
    pub accent_fold: bool,
    pub stemmer: u8,
    pub prefix_len: u8,
    pub nfields: u8,
    pub field_names: [c_char; 128],
    pub tsconfig: [c_char; 128],
    pub keyword: bool,
    pub hash: u32,
}

#[repr(C)]
pub(crate) struct CSiftWriteTarget {
    pub index: *mut c_void,
    pub mode: c_int,
    pub bulk: *mut c_void,
    pub bulk_pages: u16,
    pub bulk_taken: u16,
    pub bulk_active: u16,
    pub next: u32,
    pub have_meta: bool,
    pub _pad_meta: [u8; 3],
    pub meta: [u8; 704],
    pub spare: *mut CSiftExtent,
    pub nspare: c_int,
    pub maxspare: c_int,
    pub taken: *mut CSiftExtent,
    pub ntaken: c_int,
    pub maxtaken: c_int,
    pub expect: u64,
    pub paced: bool,
    #[cfg(feature = "testing")]
    pub npages: c_int,
}

#[repr(C)]
pub(crate) struct CSiftStreamReader {
    pub index: *mut c_void,
    pub mcxt: *mut c_void,
    pub extents: *const CSiftExtent,
    pub nextents: c_int,
    pub gen_id: u64,
    pub buf: c_int,
    pub blkno: u32,
    pub locked: bool,
    pub pin: [c_int; 8],
    pub pin_blk: [u32; 8],
    pub cur: c_int,
    pub npages: u32,
    pub pagestart: *mut u32,
    pub stream: *mut c_void,
    pub ahead: *mut c_void,
    pub ahead_arg: *mut c_void,
    pub cold: bool,
    pub slow: c_int,
    pub pf_cur: c_int,
    pub pf_limit: u32,
    pub pf_page: u32,
    pub pf_end: u32,
    pub pf_buf: c_int,
    pub pf_buf_page: u32,
    pub ra: u32,
    pub miss_page: i64,
    pub bas: *mut c_void,
}

#[repr(C)]
pub(crate) struct CSiftParLeader {
    pub pcxt: *mut c_void,
    pub aux_workers: c_int,
    pub paced: bool,
    pub snapshot: *mut c_void,
    pub shared: *mut c_void,
    pub parts: *mut c_void,
    pub walusage: *mut c_void,
    pub bufferusage: *mut c_void,
}

#[repr(C)]
pub(crate) struct CSiftParWorker {
    pub toc: *mut c_void,
    pub shared: *mut c_void,
    pub parts: *mut c_void,
    pub heap: *mut c_void,
    pub index: *mut c_void,
    pub info: *mut c_void,
    pub snapshot: *mut c_void,
    pub heaplock: c_int,
    pub indexlock: c_int,
    pub restored: bool,
}

#[repr(C)]
pub(crate) struct CSiftCheck {
    pub relid: u32,
    pub rows: *mut c_void,
    pub desc: *mut c_void,
    pub max_problems: c_int,
    pub cx: *mut c_void,
}

#[repr(C)]
pub(crate) struct CSiftOwnerSql {
    pub sql: *const c_char,
    pub nargs: c_int,
    pub types: *const u32,
    pub values: *const usize,
    pub nulls: *const c_char,
    pub read_only: bool,
    pub limit: c_long,
    pub expect: c_int,
    pub rows: Option<unsafe extern "C" fn(*mut c_void)>,
    pub out: *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(crate) struct CSiftPlanWork {
    pub joins: u64,
    pub specs: u64,
    pub legs: u64,
    pub btrees: u64,
    pub lateral_copies: u64,
    pub plan_passes: u64,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CArgMeta {
    pub cmp_type: u32,
    pub val_type: u32,
    pub collation: u32,
    pub cmp_len: i16,
    pub val_len: i16,
    pub cmp_byval: bool,
    pub val_byval: bool,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CArgState {
    pub m: *mut CArgMeta,
    pub has: bool,
    pub val_null: bool,
    pub cmp: usize,
    pub val: usize,
}

#[repr(C)]
pub(crate) struct CSiftDropStats {
    pub events: u64,
    pub owners: u64,
    pub deferred: u64,
    pub unique_heaps: u64,
    pub cleanups: u64,
    pub runs: u64,
    pub temp_read: u64,
    pub temp_written: u64,
    pub queued: u64,
    pub peak_bytes: u64,
}

#[repr(C)]
pub(crate) struct CBufferUsageHead {
    pub shared_blks_hit: i64,
    pub shared_blks_read: i64,
}

#[repr(C)]
pub(crate) struct CWalUsageHead {
    pub wal_records: i64,
    pub wal_fpi: i64,
    pub wal_bytes: u64,
}

#[repr(C)]
pub(crate) struct CErrorDataHead {
    pub _pad: [u8; 48],
    pub sqlerrcode: c_int,
    pub _pad2: c_int,
    pub message: *mut c_char,
    pub detail: *mut c_char,
}

#[repr(C)]
pub(crate) struct CParCommonHead {
    pub heaprelid: u32,
    pub indexrelid: u32,
    pub isconcurrent: bool,
    pub _pad: [u8; 3],
    pub heaplock: c_int,
    pub indexlock: c_int,
    pub pace: [u8; 24],
}

#[repr(C)]
pub(crate) struct CRusage {
    pub ru_utime: [c_long; 2],
    pub ru_stime: [c_long; 2],
    pub ru_maxrss: c_long,
    pub _rest: [c_long; 13],
}

#[repr(C)]
pub(crate) struct CMallinfo2 {
    pub arena: usize,
    pub ordblks: usize,
    pub smblks: usize,
    pub hblks: usize,
    pub hblkhd: usize,
    pub usmblks: usize,
    pub fsmblks: usize,
    pub uordblks: usize,
    pub fordblks: usize,
    pub keepcost: usize,
}

/// Exact C layout sizes/offsets queried once via `sift_crt_leaf_query(200, ..., 13)`.
#[derive(Copy, Clone, Default)]
pub(crate) struct ShmLayouts {
    pub lwlock_sz: usize,
    pub dhash_ctrl_sz: usize,
    pub dhash_shard_off: usize,
    pub dhash_shard_sz: usize,
    pub retired_sz: usize,
    pub retired_count_off: usize,
    pub retired_ovf_count_off: usize,
    pub retired_ovf_off: usize,
    pub retired_slot_off: usize,
    pub retired_shard_sz: usize,
    pub lease_tbl_sz: usize,
    pub lease_slot_sz: usize,
    pub lease_slot_off: usize,
    pub lease_claim_off: usize,
    pub lease_retired_off: usize,
    pub lease_tid_idx_off: usize,
    pub lease_extra_off: usize,
    pub tid_idx_unleased_lock_off: usize,
    pub tid_idx_unleased_total_off: usize,
    pub tid_idx_unleased_ovf_off: usize,
    pub tid_idx_unleased_used_off: usize,
    pub tid_idx_unleased_off: usize,
    pub cache_line: usize,
    pub claim_shard_sz: usize,
}

pub(crate) fn shm_layouts() -> ShmLayouts {
    let mut raw = [0usize; 24];
    // SAFETY: `case 200, i0 == 13` writes 24 `size_t` values into `raw`.
    unsafe {
        super::sift_crt_leaf_query(200, core::ptr::null(), raw.as_mut_ptr().cast(), 13);
    }
    ShmLayouts {
        lwlock_sz: raw[0],
        dhash_ctrl_sz: raw[1],
        dhash_shard_off: raw[2],
        dhash_shard_sz: raw[3],
        retired_sz: raw[4],
        retired_count_off: raw[5],
        retired_ovf_count_off: raw[6],
        retired_ovf_off: raw[7],
        retired_slot_off: raw[8],
        retired_shard_sz: raw[9],
        lease_tbl_sz: raw[10],
        lease_slot_sz: raw[11],
        lease_slot_off: raw[12],
        lease_claim_off: raw[13],
        lease_retired_off: raw[14],
        lease_tid_idx_off: raw[15],
        lease_extra_off: raw[16],
        tid_idx_unleased_lock_off: raw[17],
        tid_idx_unleased_total_off: raw[18],
        tid_idx_unleased_ovf_off: raw[19],
        tid_idx_unleased_used_off: raw[20],
        tid_idx_unleased_off: raw[21],
        cache_line: raw[22].max(64),
        claim_shard_sz: raw[23],
    }
}

pub(crate) type PgExitCb = unsafe extern "C" fn(c_int, usize);
pub(crate) type PgXactCb = unsafe extern "C" fn(c_int, *mut c_void);
pub(crate) type PgSubXactCb = unsafe extern "C" fn(c_int, u32, u32, *mut c_void);
pub(crate) type PgSyscacheCb = unsafe extern "C" fn(usize, c_int, u32);
pub(crate) type SiftDsmInitFn = crate::r3_csys_ffi::shm_dsmreg::SiftDsmInitFn;

unsafe extern "C" {
    // ---- Direct PG-exported functions ----
    pub(crate) fn MemoryContextDelete(cx: *mut c_void);
    pub(crate) fn MemoryContextReset(cx: *mut c_void);
    pub(crate) fn MemoryContextSetParent(cx: *mut c_void, new_parent: *mut c_void);
    pub(crate) fn MemoryContextRegisterResetCallback(cx: *mut c_void, cb: *mut c_void);
    pub(crate) fn MemoryContextAllocExtended(
        cx: *mut c_void,
        size: usize,
        flags: c_int,
    ) -> *mut c_void;
    pub(crate) fn MemoryContextMemAllocated(cx: *mut c_void, recurse: bool) -> usize;
    pub(crate) fn hash_destroy(hashp: *mut c_void);
    pub(crate) fn bms_next_member(a: *const c_void, prevbit: c_int) -> c_int;
    pub(crate) fn ResourceOwnerRelease(
        owner: *mut c_void,
        phase: c_int,
        is_commit: bool,
        is_top_level: bool,
    );
    pub(crate) fn ResourceOwnerDelete(owner: *mut c_void);
    pub(crate) fn BufFileClose(file: *mut c_void);
    pub(crate) fn LockBuffer(buffer: c_int, mode: c_int);
    pub(crate) fn ReleaseBuffer(buffer: c_int);
    pub(crate) fn UnlockReleaseBuffer(buffer: c_int);
    pub(crate) fn read_stream_end(stream: *mut c_void);
    pub(crate) fn relation_close(rel: *mut c_void, lockmode: c_int);
    pub(crate) fn table_close(rel: *mut c_void, lockmode: c_int);
    pub(crate) fn index_close(rel: *mut c_void, lockmode: c_int);
    pub(crate) fn RelationClose(rel: *mut c_void);
    pub(crate) fn LWLockInitialize(lock: *mut c_void, tranche_id: c_int);
    pub(crate) fn LWLockNewTrancheId() -> c_int;
    pub(crate) fn LWLockRegisterTranche(tranche_id: c_int, tranche_name: *const c_char);
    pub(crate) fn LWLockConditionalAcquire(lock: *mut c_void, mode: c_int) -> bool;
    pub(crate) fn LockRelease(tag: *const c_void, lockmode: c_int, session_lock: bool) -> bool;
    pub(crate) fn LockHeldByMe(tag: *const c_void, lockmode: c_int, session_lock: bool) -> bool;
    pub(crate) fn UnlockPage(rel: *mut c_void, blkno: u32, lockmode: c_int);
    pub(crate) fn ConditionalLockPage(rel: *mut c_void, blkno: u32, lockmode: c_int) -> bool;
    pub(crate) fn UnlockRelationForExtension(rel: *mut c_void, lockmode: c_int);
    pub(crate) fn BarrierInit(barrier: *mut c_void, num_workers: c_int);
    pub(crate) fn BarrierAttach(barrier: *mut c_void) -> c_int;
    pub(crate) fn BarrierDetach(barrier: *mut c_void) -> bool;
    pub(crate) fn ConditionVariableInit(cv: *mut c_void);
    pub(crate) fn ConditionVariableBroadcast(cv: *mut c_void);
    pub(crate) fn ConditionVariablePrepareToSleep(cv: *mut c_void);
    pub(crate) fn ConditionVariableCancelSleep() -> bool;
    pub(crate) fn TerminateBackgroundWorker(handle: *mut c_void);
    pub(crate) fn WaitForBackgroundWorkerShutdown(handle: *mut c_void) -> c_int;
    pub(crate) fn WaitEventExtensionNew(name: *const c_char) -> u32;
    pub(crate) fn pgstat_get_wait_event(wait_event_info: u32) -> *const c_char;
    pub(crate) fn pgstat_report_activity(state: c_int, cmd_str: *const c_char);
    pub(crate) fn pg_usleep(microsec: c_long);
    pub(crate) fn hash_bytes(k: *const u8, keylen: c_int) -> u32;
    pub(crate) fn get_opclass_family(opclass: u32) -> u32;
    pub(crate) fn get_am_name(amoid: u32) -> *mut c_char;
    pub(crate) fn get_rel_relkind(relid: u32) -> c_char;
    pub(crate) fn get_rel_name(relid: u32) -> *mut c_char;
    pub(crate) fn get_rel_namespace(relid: u32) -> u32;
    pub(crate) fn get_namespace_name(nspid: u32) -> *mut c_char;
    pub(crate) fn get_database_name(dbid: u32) -> *mut c_char;
    pub(crate) fn get_func_name(funcid: u32) -> *mut c_char;
    pub(crate) fn get_element_type(typid: u32) -> u32;
    pub(crate) fn get_op_opfamily_strategy(opno: u32, opfamily: u32) -> c_int;
    pub(crate) fn IndexGetRelation(index_id: u32, missing_ok: bool) -> u32;
    pub(crate) fn GetUserId() -> u32;
    pub(crate) fn GetSessionUserId() -> u32;
    pub(crate) fn GetOuterUserId() -> u32;
    pub(crate) fn has_privs_of_role(member: u32, role: u32) -> bool;
    pub(crate) fn GetCurrentSubTransactionId() -> u32;
    pub(crate) fn GetCurrentStatementStartTimestamp() -> i64;
    pub(crate) fn GetCurrentCommandId(used: bool) -> u32;
    pub(crate) fn IsTransactionState() -> bool;
    pub(crate) fn IsInParallelMode() -> bool;
    pub(crate) fn GetTopFullTransactionIdIfAny() -> u64;
    pub(crate) fn get_hash_memory_limit() -> usize;
    pub(crate) fn CacheRegisterSyscacheCallback(cacheid: c_int, func: PgSyscacheCb, arg: usize);
    pub(crate) fn pg_prng_uint64_range(state: *mut c_void, rmin: u64, rmax: u64) -> u64;
    pub(crate) fn dsa_detach(area: *mut c_void);
    pub(crate) fn dsa_get_total_size(area: *mut c_void) -> usize;
    pub(crate) fn initStringInfo(str: *mut c_void);
    pub(crate) fn appendBinaryStringInfo(str: *mut c_void, data: *const c_char, datalen: c_int);
    pub(crate) fn DefineCustomIntVariable(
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
    pub(crate) fn DefineCustomStringVariable(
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
    pub(crate) fn DefineCustomBoolVariable(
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
    pub(crate) fn SetConfigOption(
        name: *const c_char,
        value: *const c_char,
        context: c_int,
        source: c_int,
    );
    pub(crate) fn RegisterXactCallback(callback: PgXactCb, arg: *mut c_void);
    pub(crate) fn RegisterSubXactCallback(callback: PgSubXactCb, arg: *mut c_void);
    pub(crate) fn on_proc_exit(function: PgExitCb, arg: usize);
    pub(crate) fn before_shmem_exit(function: PgExitCb, arg: usize);
    pub(crate) fn GetExplainExtensionId(extension_name: *const c_char) -> c_int;
    pub(crate) fn RegisterExtensionExplainOption(option_name: *const c_char, handler: *mut c_void);
    pub(crate) fn standard_ExecutorStart(qd: *mut c_void, eflags: c_int);
    pub(crate) fn standard_ExecutorFinish(qd: *mut c_void);
    pub(crate) fn XidInMVCCSnapshot(xid: u32, snapshot: *mut c_void) -> bool;
    pub(crate) fn TransactionIdDidCommit(xid: u32) -> bool;
    pub(crate) fn TransactionIdDidAbort(xid: u32) -> bool;
    pub(crate) fn TransactionIdIsInProgress(xid: u32) -> bool;
    pub(crate) fn TransactionIdIsCurrentTransactionId(xid: u32) -> bool;
    pub(crate) fn smgrGetPendingDeletes(for_commit: bool, ptr: *mut *mut CRelFileLocator) -> c_int;
    pub(crate) fn CommandCounterIncrement();
    pub(crate) fn LogAccessExclusiveLock(db_oid: u32, rel_oid: u32);
    pub(crate) fn pfree(ptr: *mut c_void);
    pub(crate) fn FreeErrorData(edata: *mut c_void);

    // ---- libc helpers (for memcensus / memtrack / par sigmask) ----
    pub(crate) fn getrusage(who: c_int, usage: *mut CRusage) -> c_int;
    pub(crate) fn malloc_trim(pad: usize) -> c_int;
    pub(crate) fn mallinfo2() -> CMallinfo2;
    pub(crate) fn sigfillset(set: *mut c_void) -> c_int;
    pub(crate) fn pthread_sigmask(how: c_int, set: *const c_void, oldset: *mut c_void) -> c_int;
    pub(crate) fn pthread_atfork(
        prepare: Option<unsafe extern "C" fn()>,
        parent: Option<unsafe extern "C" fn()>,
        child: Option<unsafe extern "C" fn()>,
    ) -> c_int;

    // ---- Direct PG-exported globals ----
    pub(crate) static mut work_mem: c_int;
    pub(crate) static mut maintenance_work_mem: c_int;
    pub(crate) static mut autovacuum_work_mem: c_int;
    pub(crate) static mut MaxConnections: c_int;
    pub(crate) static mut MyDatabaseId: u32;
    pub(crate) static mut MyProcPid: c_int;
    pub(crate) static mut MyProcNumber: c_int;
    pub(crate) static mut MyStartTimestamp: i64;
    pub(crate) static mut ParallelWorkerNumber: c_int;
    pub(crate) static mut io_combine_limit: c_int;
    pub(crate) static mut effective_io_concurrency: c_int;
    pub(crate) static mut max_worker_processes: c_int;
    pub(crate) static mut max_parallel_workers: c_int;
    pub(crate) static mut max_parallel_workers_per_gather: c_int;
    pub(crate) static mut parallel_leader_participation: bool;
    pub(crate) static mut CurrentResourceOwner: *mut c_void;
    pub(crate) static mut CurrentMemoryContext: *mut c_void;
    pub(crate) static mut TopMemoryContext: *mut c_void;
    pub(crate) static mut MessageContext: *mut c_void;
    pub(crate) static mut TopTransactionContext: *mut c_void;
    pub(crate) static mut CacheMemoryContext: *mut c_void;
    pub(crate) static mut InterruptPending: c_int;
    pub(crate) static mut InterruptHoldoffCount: u32;
    pub(crate) static mut QueryCancelPending: c_int;
    pub(crate) static mut QueryCancelHoldoffCount: u32;
    pub(crate) static mut ProcDiePending: c_int;
    pub(crate) static mut error_context_stack: *mut c_void;
    pub(crate) static mut IsUnderPostmaster: bool;
    pub(crate) static mut MyBackendType: c_int;
    pub(crate) static mut SharedInvalidMessageCounter: u64;
    pub(crate) static mut pg_global_prng_state: [u64; 2];
    pub(crate) static mut pgBufferUsage: CBufferUsageHead;
    pub(crate) static mut pgWalUsage: CWalUsageHead;
    pub(crate) static mut MyBgworkerEntry: *mut c_void;
    pub(crate) static mut planner_hook: *mut c_void;
    pub(crate) static mut get_relation_info_hook: Option<RelInfoHook>;
    pub(crate) static mut set_rel_pathlist_hook: *mut c_void;
    pub(crate) static mut set_join_pathlist_hook: *mut c_void;
    pub(crate) static mut create_upper_paths_hook: *mut c_void;
    pub(crate) static mut ExecutorStart_hook: Option<ExecStartHook>;
    pub(crate) static mut ExecutorRun_hook: *mut c_void;
    pub(crate) static mut ExecutorFinish_hook: Option<ExecFinishHook>;
    pub(crate) static mut ProcessUtility_hook: *mut c_void;
    pub(crate) static mut object_access_hook: Option<ObjectAccessHook>;
    pub(crate) static mut explain_per_plan_hook: Option<ExplainPerPlanHook>;
    pub(crate) static mut explain_per_node_hook: Option<ExplainPerNodeHook>;

    // ---- Globals owned in `core_rt_pg.c` / `core_rt_pg_ext.c` ----
    pub(crate) static mut sift_backend_cache_kb: c_int;
    pub(crate) static mut sift_new_format_journal: bool;
    pub(crate) static mut sift_log_min_duration: c_int;
    pub(crate) static mut sift_max_maint_workers_val: c_int;
    pub(crate) static mut sift_r3_census_kb_val: c_int;
    pub(crate) static mut sift_r3_session_build_val: *mut c_char;
    pub(crate) static mut sift_r3_before_hooks: CR3Hooks;
    pub(crate) static mut sift_r3_sift_hooks: CR3Hooks;
    pub(crate) static mut sift_r3_plan_bypass: bool;
    pub(crate) static mut sift_r3_explain_ext_id: c_int;
    pub(crate) static mut sift_shared_cache_kb: c_int;
    pub(crate) static mut sift_max_server_memory_usage: c_int;
    #[cfg(feature = "testing")]
    pub(crate) static mut sift_cache_stress: bool;
    #[cfg(feature = "testing")]
    pub(crate) static mut sift_test_progress_gate: c_int;
    #[cfg(feature = "testing")]
    pub(crate) static mut sift_test_progress_off: bool;
    #[cfg(feature = "testing")]
    pub(crate) static mut sift_test_create_format1: bool;
    #[cfg(feature = "testing")]
    pub(crate) static mut sift_test_ahead_cold: bool;
    #[cfg(feature = "testing")]
    pub(crate) static mut sift_backend_visits: [u64; 4096];
    #[cfg(feature = "testing")]
    pub(crate) static mut sift_test_sr_demand: u64;
    #[cfg(feature = "testing")]
    pub(crate) static mut sift_test_sr_ahead: u64;
    #[cfg(feature = "testing")]
    pub(crate) static mut sift_test_disk_blocks: c_int;
    #[cfg(feature = "testing")]
    pub(crate) static mut sift_test_worker_lease_ms: c_int;
    #[cfg(feature = "testing")]
    pub(crate) static mut sift_test_par_workers: c_int;
    #[cfg(feature = "testing")]
    pub(crate) static mut sift_r3_last_work: CSiftPlanWork;
    #[cfg(feature = "testing")]
    pub(crate) static mut sift_r3_census_prev_run: *mut c_void;
    #[cfg(feature = "testing")]
    pub(crate) static mut sift_r3_census_prev_util: *mut c_void;
    #[cfg(feature = "testing")]
    pub(crate) static mut sift_enable_shared_cache_val: bool;
    #[cfg(feature = "testing")]
    pub(crate) static mut sift_r3_test_limits_val: *mut c_char;

    // ---- Untouched C-module functions & globals ----
    pub(crate) fn sift_dsm_try(
        name: *const c_char,
        size: usize,
        init: SiftDsmInitFn,
    ) -> *mut c_void;
    pub(crate) fn sift_shm_create_context(name: *const c_char) -> *mut c_void;
    pub(crate) fn sift_tranche_shared(name: *const c_char) -> c_int;
    pub(crate) fn sift_dsm_code_id() -> *const c_char;
    pub(crate) fn sift_catalog() -> *const CSiftCatalog;
    pub(crate) fn sift_catalog_absent() -> bool;
    pub(crate) static mut sift_catalog_state: c_int;
    pub(crate) fn sift_dir_free(snap: *mut c_void);
    pub(crate) fn sift_maint_standby_info(n: *mut c_int, floor: *mut u64) -> bool;
    pub(crate) fn sift_maint_aux_workers(delta: c_int);
    pub(crate) fn sift_maint_table() -> *mut c_void;
    pub(crate) fn sift_maint_rel_vacuum_begin(relid: u32, drain: bool) -> bool;
    pub(crate) fn sift_maint_rel_vacuum_end(relid: u32, drain: bool, ok: bool);
    pub(crate) fn sift_maint_assign_max_workers(newval: c_int, extra: *mut c_void);
    pub(crate) fn sift_col_track_init();
    pub(crate) fn sift_col_ric_record(relid: u32, col_am: u32);
    pub(crate) fn sift_col_track_dropping(indexid: u32, heapid: u32, concurrent: bool);
    pub(crate) fn sift_col_alter_check(idx: *mut c_void, before: usize);
    pub(crate) fn sift_col_is_index(rel: *mut c_void) -> bool;
    pub(crate) fn sift_col_is_scope_journal(rel: *mut c_void) -> bool;
    pub(crate) fn sift_col_is_index_oid(relid: u32) -> bool;
    pub(crate) fn sift_keystore_follow_owner(heapid: u32);
    pub(crate) fn sift_list_lookup_reset(idx: *mut c_void, before: usize);
    pub(crate) fn sift_lane_alter_refuse(idx: *mut c_void, what: *const c_char);
    pub(crate) fn sift_tbl_is_table(rel: *mut c_void) -> bool;
    pub(crate) fn sift_am_oid_is_derived(am: u32) -> bool;
    pub(crate) fn sift_derived_options_async_refresh(opts: *const c_void) -> bool;
    pub(crate) fn sift_derived_allows_async_refresh(idx: *mut c_void) -> bool;
    pub(crate) fn sift_derived_wants_restart(idx: *mut c_void) -> bool;
    pub(crate) fn sift_f2_pace_fg_leave();
    pub(crate) fn sift_f2_pace_reset();
    pub(crate) fn sift_f2_pace_begin();
    pub(crate) fn sift_f2_pace_pages(pages: usize);
    pub(crate) fn sift_f2_pace_capture(out: *mut c_void) -> bool;
    pub(crate) fn sift_f2_pace_attach_parallel(p: *const c_void);
    pub(crate) fn sift_f2_pace_detach_parallel();
    pub(crate) fn sift_f2_pace_advance_wal(bytes: u64);
    pub(crate) fn sift_library_build() -> *const c_char;
    pub(crate) static sift_f2_inspect_ops: u8;
    pub(crate) static sift_f1_table_inspect_ops: u8;
    pub(crate) static sift_directory_inspect_ops: u8;
    pub(crate) static mut sift_maint_ring: *mut c_void;
    pub(crate) static mut sift_async_maintenance: bool;
    pub(crate) static mut sift_parallel_scan: bool;
    pub(crate) static mut sift_drop_stats: CSiftDropStats;
    pub(crate) static mut sift_xlog_pages_written: u64;
    pub(crate) static mut sift_maintenance_work_mem: c_int;
    pub(crate) static mut sift_format_version: c_int;
    pub(crate) static mut sift_format_write_ceiling: c_int;
    #[cfg(feature = "testing")]
    pub(crate) static mut sift_test_fail_pages: c_int;
    #[cfg(feature = "testing")]
    pub(crate) static mut sift_test_max_extents: c_int;
    #[cfg(feature = "testing")]
    pub(crate) static mut sift_test_segfmt: c_int;
}

/// Rust mirror of `static inline bool sift_db_has_extension(void)` (`src/core/catalog.h`).
#[inline]
pub(crate) unsafe fn sift_db_has_extension() -> bool {
    // SAFETY: reads/primes `sift_catalog_state` on the PostgreSQL backend thread.
    unsafe {
        if sift_catalog_state == 0 {
            let _ = sift_catalog();
        }
        sift_catalog_state == 2
    }
}

/// Rust mirror of `static inline void sift_page_init(Page, SiftPageType, uint64)` (`src/core/page.h`).
#[inline]
pub(crate) unsafe fn sift_page_init_data(page: *mut c_void, ptype: u16, gen_id: u64) {
    // SAFETY: `page` points to an 8192-byte PostgreSQL page buffer.
    unsafe {
        let b = page.cast::<u8>();
        core::ptr::write_bytes(b, 0, 8192);
        *b.add(12).cast::<u16>() = 24;
        *b.add(14).cast::<u16>() = 8176;
        *b.add(16).cast::<u16>() = 8176;
        *b.add(18).cast::<u16>() = 8192 | 4;
        *b.add(8176).cast::<u16>() = ptype;
        *b.add(8184).cast::<u64>() = gen_id;
    }
}

/// Rust mirror of `SiftPageSetUsed(page, n)` (`src/core/page.h`).
#[inline]
pub(crate) unsafe fn sift_page_set_used(page: *mut c_void, used: u16) {
    // SAFETY: sets `PageHeaderData.pd_lower = 24 + used`.
    unsafe {
        *page.cast::<u8>().add(12).cast::<u16>() = 24u16.wrapping_add(used);
    }
}

/// Rust mirror of `sift_phase_visit(id)` (`src/core/bounds.h`).
#[inline]
pub(crate) unsafe fn sift_phase_visit(res_id: c_int) {
    #[cfg(feature = "testing")]
    if res_id >= 0 && (res_id as usize) < 256 {
        // SAFETY: increments backend-local visit counter array.
        unsafe {
            sift_backend_visits[res_id as usize] =
                sift_backend_visits[res_id as usize].wrapping_add(1);
        }
    }
    #[cfg(not(feature = "testing"))]
    let _ = res_id;
}
