//! Direct PostgreSQL-exported symbols, untouched C-module symbols, and
//! C-compatible layout definitions used by the `crt` leaf dispatchers.

use core::ffi::{c_char, c_int, c_long, c_void};

#[allow(unused_imports)]
pub(crate) use crate::abi::consts::{
    ACCESS_EXCLUSIVE_LOCK, ACCESS_SHARE_LOCK, B_AUTOVAC_WORKER, B_BACKEND, BTREE_AM_OID,
    BUFFER_LOCK_EXCLUSIVE, BUFFER_LOCK_SHARE, BUFFER_LOCK_UNLOCK, DEPENDENCY_NORMAL,
    EXCLUSIVE_LOCK, GUC_DISALLOW_IN_AUTO_FILE, GUC_DISALLOW_IN_FILE, GUC_NO_RESET,
    GUC_NO_RESET_ALL, GUC_NO_SHOW_ALL, GUC_NOT_IN_SAMPLE, GUC_UNIT_KB, GUC_UNIT_MS,
    INDEX_RELATION_ID, INT8ARRAYOID, MAX_KILOBYTES, NO_LOCK, OAT_DROP, OAT_POST_ALTER,
    OAT_POST_CREATE, PERFORM_DELETION_CONCURRENTLY, PGC_S_OVERRIDE, PGC_SIGHUP, PGC_SUSET,
    PGC_USERSET, RELATION_RELATION_ID, ROW_EXCLUSIVE_LOCK, SHARE_LOCK,
    SHARE_UPDATE_EXCLUSIVE_LOCK, SIFT_BGW_BUILD_OFFSET, SIFT_CHECK_WHOLE, SIFT_DSM_CODE_ID_BYTES,
    SPI_OK_SELECT, SUBXACT_EVENT_ABORT_SUB, SUBXACT_EVENT_COMMIT_SUB, XACT_EVENT_ABORT,
    XACT_EVENT_COMMIT, XACT_EVENT_PARALLEL_ABORT, XACT_EVENT_PARALLEL_COMMIT,
    XACT_EVENT_PRE_COMMIT, XACT_EVENT_PRE_PREPARE, XACT_EVENT_PREPARE,
};
#[allow(unused_imports)]
pub(crate) use crate::abi::pg_types::{
    CBufferUsageHead, CErrorDataHead, CMallinfo2, CRelFileLocator, CRusage, CWalUsageHead,
    PgExitCb, PgSubXactCb, PgSyscacheCb, PgXactCb,
};
#[allow(unused_imports)]
pub(crate) use crate::abi::sift_types::{CSiftCatalog, CSiftMaintOptions};
#[allow(unused_imports)]
pub(crate) use crate::pg::externs::{
    BarrierAttach, BarrierDetach, BarrierInit, BufFileClose, CacheMemoryContext,
    CacheRegisterSyscacheCallback, CommandCounterIncrement, ConditionVariableBroadcast,
    ConditionVariableCancelSleep, ConditionVariableInit, ConditionVariablePrepareToSleep,
    ConditionalLockPage, CurrentMemoryContext, CurrentResourceOwner, DefineCustomBoolVariable,
    DefineCustomIntVariable, DefineCustomStringVariable, FreeErrorData, GetCurrentCommandId,
    GetCurrentStatementStartTimestamp, GetCurrentSubTransactionId, GetExplainExtensionId,
    GetOuterUserId, GetSessionUserId, GetTopFullTransactionIdIfAny, GetUserId, IndexGetRelation,
    InterruptHoldoffCount, InterruptPending, IsInParallelMode, IsTransactionState,
    IsUnderPostmaster, LWLockConditionalAcquire, LWLockInitialize, LWLockNewTrancheId,
    LWLockRegisterTranche, LockBuffer, LockHeldByMe, LockRelease, LogAccessExclusiveLock,
    MaxConnections, MemoryContextAllocExtended, MemoryContextDelete, MemoryContextMemAllocated,
    MemoryContextRegisterResetCallback, MemoryContextReset, MemoryContextSetParent, MessageContext,
    MyBackendType, MyBgworkerEntry, MyDatabaseId, MyProcNumber, MyProcPid, MyStartTimestamp,
    ParallelWorkerNumber, ProcDiePending, QueryCancelHoldoffCount, QueryCancelPending,
    RegisterExtensionExplainOption, RegisterSubXactCallback, RegisterXactCallback, RelationClose,
    ReleaseBuffer, ResourceOwnerDelete, ResourceOwnerRelease, SetConfigOption,
    SharedInvalidMessageCounter, TerminateBackgroundWorker, TopMemoryContext,
    TopTransactionContext, TransactionIdDidAbort, TransactionIdDidCommit,
    TransactionIdIsCurrentTransactionId, TransactionIdIsInProgress, UnlockPage,
    UnlockRelationForExtension, UnlockReleaseBuffer, WaitEventExtensionNew,
    WaitForBackgroundWorkerShutdown, XidInMVCCSnapshot, appendBinaryStringInfo,
    autovacuum_work_mem, before_shmem_exit, bms_next_member, dsa_detach, dsa_get_total_size,
    effective_io_concurrency, error_context_stack, get_am_name, get_database_name,
    get_element_type, get_func_name, get_hash_memory_limit, get_namespace_name,
    get_op_opfamily_strategy, get_opclass_family, get_rel_name, get_rel_namespace, get_rel_relkind,
    getrusage, has_privs_of_role, hash_bytes, hash_destroy, index_close, initStringInfo,
    io_combine_limit, maintenance_work_mem, mallinfo2, malloc_trim, max_parallel_workers,
    max_parallel_workers_per_gather, max_worker_processes, on_proc_exit,
    parallel_leader_participation, pfree, pg_global_prng_state, pg_prng_uint64_range, pg_usleep,
    pgBufferUsage, pgWalUsage, pgstat_get_wait_event, pgstat_report_activity, pthread_atfork,
    pthread_sigmask, read_stream_end, relation_close, sigfillset, sift_library_build,
    smgrGetPendingDeletes, standard_ExecutorFinish, standard_ExecutorStart, table_close, work_mem,
};
pub(crate) use sift_abi::ffi::CSiftExtent;
pub(crate) use sift_abi::pg::INVALID_BUFFER;

pub(crate) const SIFT_MAINT_MAX_WORKERS: c_int = crate::abi::consts::SIFT_MAINT_MAX_WORKERS as c_int;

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
pub(crate) struct CParCommonHead {
    pub heaprelid: u32,
    pub indexrelid: u32,
    pub isconcurrent: bool,
    pub _pad: [u8; 3],
    pub heaplock: c_int,
    pub indexlock: c_int,
    pub pace: [u8; 24],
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

pub(crate) type SiftDsmInitFn = crate::r3_csys_ffi::shm_dsmreg::SiftDsmInitFn;

unsafe extern "C" {
    // ---- Direct PG hook globals (not in crate::pg::externs) ----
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
    pub(crate) static sift_f2_inspect_ops: u8;
    pub(crate) static sift_f1_table_inspect_ops: u8;
    pub(crate) static sift_directory_inspect_ops: u8;
    pub(crate) static mut sift_maint_ring: *mut c_void;
    pub(crate) static mut sift_async_maintenance: bool;
    pub(crate) static mut sift_parallel_scan: bool;
    pub(crate) static mut sift_drop_stats: CSiftDropStats;
    pub(crate) static mut sift_maintenance_work_mem: c_int;
    pub(crate) static mut sift_format_version: c_int;
    pub(crate) static mut sift_format_write_ceiling: c_int;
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
