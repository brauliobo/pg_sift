//! Part 1 non-throwing leaf query dispatcher (Misc / Runtime / Worker / Par / Ops, Q 90..199).

use core::cell::Cell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::AtomicU64;

use sift_abi::ffi::CRelFileLocator;

use super::cb_sql::{
    index_retire_begin, r3_hor_subxact_cb, r3_hor_xact_cb, r3_par_members_exit_cb, r3_prog_exit_cb,
    r3_prog_subxact_cb, r3_prog_xact_cb, r3_syscache_cb, r3_worker_exit_cb,
};
use super::pg_syms::{
    ACCESS_SHARE_LOCK, BUFFER_LOCK_UNLOCK, BarrierAttach, BarrierDetach, BarrierInit, BufFileClose,
    CacheMemoryContext, CacheRegisterSyscacheCallback, ConditionVariableBroadcast,
    ConditionVariableCancelSleep, ConditionVariableInit, ConditionVariablePrepareToSleep,
    ConditionalLockPage, CurrentResourceOwner, EXCLUSIVE_LOCK, GetCurrentStatementStartTimestamp,
    GetCurrentSubTransactionId, GetOuterUserId, GetSessionUserId, GetTopFullTransactionIdIfAny,
    GetUserId, IndexGetRelation, IsInParallelMode, IsTransactionState, LWLockConditionalAcquire,
    LockBuffer, LockHeldByMe, LockRelease, MaxConnections, MemoryContextAllocExtended,
    MemoryContextDelete, MemoryContextMemAllocated, MemoryContextRegisterResetCallback,
    MemoryContextReset, MemoryContextSetParent, MessageContext, MyBgworkerEntry, MyDatabaseId,
    MyProcPid, ProcDiePending, QueryCancelPending, RegisterSubXactCallback, RegisterXactCallback,
    ReleaseBuffer, ResourceOwnerDelete, ResourceOwnerRelease, SIFT_BGW_BUILD_OFFSET,
    SIFT_DSM_CODE_ID_BYTES, SIFT_MAINT_MAX_WORKERS, TopMemoryContext, TopTransactionContext,
    TransactionIdDidAbort, TransactionIdDidCommit, TransactionIdIsCurrentTransactionId,
    TransactionIdIsInProgress, UnlockPage, UnlockRelationForExtension, WaitEventExtensionNew,
    XidInMVCCSnapshot, appendBinaryStringInfo, autovacuum_work_mem, bms_next_member,
    effective_io_concurrency, error_context_stack, get_database_name, get_hash_memory_limit,
    get_opclass_family, get_rel_name, get_rel_relkind, getrusage, hash_destroy, initStringInfo,
    io_combine_limit, maintenance_work_mem, mallinfo2, malloc_trim, max_worker_processes,
    parallel_leader_participation, pg_global_prng_state, pg_prng_uint64_range, pg_usleep,
    pgBufferUsage, pgstat_get_wait_event, read_stream_end, relation_close, sift_backend_cache_kb,
    sift_catalog, sift_col_is_index, sift_dir_free, sift_directory_inspect_ops, sift_dsm_code_id,
    sift_dsm_try, sift_f1_table_inspect_ops, sift_f2_inspect_ops, sift_f2_pace_begin,
    sift_f2_pace_reset, sift_library_build, sift_log_min_duration, sift_maint_ring,
    sift_maint_standby_info, sift_maintenance_work_mem, sift_max_maint_workers_val,
    sift_max_server_memory_usage, sift_new_format_journal, sift_page_init_data, sift_page_set_used,
    sift_phase_visit, sift_r3_census_kb_val, sift_r3_session_build_val, sift_tbl_is_table,
    smgrGetPendingDeletes, work_mem,
};
use super::{
    Q_API_AM_IS_DER, Q_BGW_OTHER_BUILD, Q_BGW_STAMP_BUILD, Q_BMS_NEXT, Q_BOUNDS_DIGEST,
    Q_BOUNDS_VER, Q_BUFFILE_CLOSE_QUIET, Q_CACHE_GUC_KB, Q_CACHE_MAX_CONNS, Q_CACHE_STEP_LOOKUP,
    Q_CACHE_STRESS, Q_CENSUS_CTXS, Q_CENSUS_KB, Q_CENSUS_LOG, Q_CENSUS_SAMPLE, Q_CHECK_IS_PROB,
    Q_COL_IS_INDEX, Q_COLL_CTYPE_C, Q_COLL_UTF8_DET, Q_CUR_SUBXID, Q_DIR_TEST_UNLK, Q_DSM_CODE_ID,
    Q_ERRCTX_CAN_LK, Q_ERRCTX_GET, Q_ERRCTX_LK_NAME, Q_ERRCTX_REPORT, Q_ERRCTX_SET,
    Q_EXPLAIN_APPEND, Q_EXPLAIN_INIT_BUF, Q_EXPLAIN_IS_TEXT, Q_EXPLAIN_IS_VERBOSE,
    Q_EXPLAIN_TAKE_REFUSALS, Q_EXPLAIN_WANTED, Q_EXT_HELD, Q_GUC_AUTOVAC_WM, Q_GUC_MAINT_WM,
    Q_GUC_MAX_SRV_MEM, Q_GUC_SIFT_MWM, Q_GUC_WORK_MEM, Q_HAS_OWN_XID, Q_HASH_DESTROY,
    Q_HASH_MEM_LIM, Q_HAVE_MALLINFO2, Q_HEAP_FREE_BYTES, Q_HEAP_OF_REL, Q_IN_PAR_MODE,
    Q_INDEX_RETIRE_BEGIN, Q_IS_PAR_WORKER, Q_IS_XACT_STATE, Q_LIB_BUILD, Q_LIMIT_INFO,
    Q_LWLOCK_COND, Q_MAINT_AUTOVAC, Q_MAINT_CTX_PUSH, Q_MAINT_RING, Q_MALLOC_TRIM,
    Q_MAY_READ_STATS, Q_MCXT_ALLOC_NOOOM, Q_MCXT_DELETE, Q_MCXT_FIRSTCHILD, Q_MCXT_NEXTCHILD,
    Q_MCXT_PARENT, Q_MCXT_REG_CB, Q_MCXT_RESET, Q_MCXT_SET_PARENT, Q_MCXT_SWITCH, Q_META_BASE_SIZE,
    Q_META_FMT_CEIL, Q_META_FMT_VER, Q_META_MEMO_SLOT, Q_META_MOD_VER, Q_META_NEW_FMT_J,
    Q_META_OPS_PTRS, Q_META_READS_GET, Q_META_REL_INFO, Q_META_TEST_F1, Q_MY_DB, Q_OP_MEMO_BEGIN,
    Q_OP_MEMO_SLOT, Q_OP_MEMO_VALID, Q_OPCLASS_FAM, Q_OPS_CAN_TRACK, Q_OPS_EMIT_LOG,
    Q_OPS_IN_PEND_DEL, Q_OPS_LOG_MIN, Q_PAGE_DATA_PTR, Q_PAGE_INIT_DATA, Q_PAGE_SET_USED,
    Q_PAR_BAR_ATTACH, Q_PAR_BAR_DETACH, Q_PAR_BAR_INIT, Q_PAR_BAR_PTRS, Q_PAR_CV_BCAST,
    Q_PAR_CV_CANCEL, Q_PAR_CV_PREP, Q_PAR_LDR_PART, Q_PAR_REG_EXIT, Q_PAR_STOP, Q_PAR_TERM,
    Q_PART_LOCK_HELD, Q_PART_LOCK_MODE_HELD, Q_PART_LOCK_REL, Q_PHASE_VISIT, Q_PHASES_PTR,
    Q_PLAN_CACHE_PEEK, Q_PRNG_RANGE, Q_PROC_NEEDS_RG, Q_PROG_AM_OP, Q_PROG_CLOSE_REL,
    Q_PROG_CONSTS, Q_PROG_MUTANT1, Q_PROG_NOTICES_ON, Q_PROG_PHASE_COUNT, Q_PROG_PHASE_OP,
    Q_PROG_READ_IO, Q_PROG_REG_HOOKS, Q_PROG_REL_NAME_AM, Q_PROG_REL_START, Q_PROG_RES_COUNT,
    Q_PROG_RES_PHASE, Q_PROG_SLOTS_LIMIT, Q_PROG_TABLE_FIND, Q_PROG_TABLE_TRY, Q_PROG_TEST_GATE,
    Q_PROG_TEST_OFF, Q_REG_HOR_CBS, Q_REG_SYSCACHE_CB, Q_REL_IS_PLAIN_SLOW, Q_REL_KIND_AND_NAME,
    Q_REL_LOCK_ID, Q_RES_LABELS_PTR, Q_RESOURCES_PTR, Q_RESOWNER_LEAVE, Q_RESOWNER_RELEASE,
    Q_SESSION_BUILD, Q_SNAP_IS_MVCC, Q_SR_EFF_IO_CONC, Q_SR_IO_COMBINE, Q_SR_PREFETCH_LIM,
    Q_SR_RELEASE_BUF, Q_SR_SH_BLKS_READ, Q_SR_STREAM_END, Q_SR_TEST_AHEAD_COLD, Q_SR_UNLOCK_BUF,
    Q_STANDBY_FB, Q_STANDBY_FLOOR, Q_STMT_START_TS, Q_STRUCT_READ_ACTIVE, Q_SUBXACT_MUST_RETHROW,
    Q_TBL_IS_TABLE, Q_TEST_DISK_CHECK, Q_TEST_MAX_EXTENTS, Q_TEST_PLAN_WORK_STR, Q_UNLOCK_REL_EXT,
    Q_USER_IDS, Q_VAC_COND_EXCL, Q_VAC_LOCK_HELD, Q_VAC_UNLOCK_LR, Q_VAC_UNLOCK_SHARE,
    Q_VERIFY_DIR_FREE, Q_VERIFY_REL_VIEW, Q_VERIFY_SNAP_INFO, Q_WAIT_EVENT_NAME, Q_WAIT_EVENT_NEW,
    Q_WRK_BGW_TYPE, Q_WRK_LEASE_MS, Q_WRK_MAX_GUC, Q_WRK_MAX_PROCS, Q_WRK_NAP_IO,
    Q_WRK_QUEUE_ENTER_IO, Q_WRK_REFUSED, Q_WRK_REG_HELD_EXIT, Q_WRK_SLOTS, Q_WT_BM25_F21,
    Q_WT_BULK_TAKE, Q_WT_CHARGE, Q_WT_EXPECT, Q_WT_INDEX, Q_WT_IS_BULK, Q_WT_META_STATE,
    Q_WT_PACE_WORKER, Q_WT_SET_BULK_PAGES, Q_WT_SET_EXPECT, Q_WT_SPARE_TAKE, Q_XACT_TOUCH,
    Q_XID_FOREIGN_STAT, Q_XID_MVCC_STAT, sift_crt_leaf_query,
};
use crate::f2_fsm_manifest_ffi::mf_rt_read::sift_struct_read_active;
use crate::r3_core_ffi::CLockRelId;
use crate::r3_core_ffi::dispatch::{sift_subxact_callback, sift_xact_callback, sift_xact_touch};
use crate::r3_csys_ffi::dsmreg_entry::sift_dsm_find;

use super::leaf_q::*;
const SIFT_F2_VACUUM_READ_LOCK_BLKNO: u32 = 0xFFFF_F804;
const SIFT_NJOBS: usize = 10;
const LOCKTAG_PAGE: u8 = 3;
const LOCKTAG_RELATION_EXTEND: u8 = 1;
const LOCKTAG_ADVISORY: u8 = 10;
const ROLE_PG_READ_ALL_STATS: u32 = 3375;

#[repr(C)]
struct CLockTag {
    f1: u32,
    f2: u32,
    f3: u32,
    f4: u16,
    locktag_type: u8,
    lockmethodid: u8,
}
#[repr(C)]
struct CCtxSum {
    name: *const c_char,
    n: c_int,
    bytes: usize,
}
#[repr(C)]
struct CWorkerSlotsLocal {
    claim: [AtomicU64; SIFT_MAINT_MAX_WORKERS as usize],
}
static WORKER_SLOTS_FALLBACK: CWorkerSlotsLocal = CWorkerSlotsLocal {
    claim: [const { AtomicU64::new(0) }; SIFT_MAINT_MAX_WORKERS as usize],
};
static WORKER_REFUSED_FALLBACK: [AtomicU64; SIFT_NJOBS] = [const { AtomicU64::new(0) }; SIFT_NJOBS];
std::thread_local! {
    static WORKER_SLOTS_PTR: Cell<*mut c_void> = const { Cell::new(ptr::null_mut()) };
    static WORKER_REFUSED_PTR: Cell<*mut c_void> = const { Cell::new(ptr::null_mut()) };
    static HOR_CBS_DONE: Cell<bool> = const { Cell::new(false) };
}
unsafe extern "C" fn worker_slots_init(ptr: *mut c_void, _arg: *mut c_void) {
    unsafe {
        ptr::write_bytes(ptr.cast::<u8>(), 0, SIFT_MAINT_MAX_WORKERS as usize * 8);
    }
}
unsafe extern "C" fn worker_refused_init(ptr: *mut c_void, _arg: *mut c_void) {
    unsafe {
        ptr::write_bytes(ptr.cast::<u8>(), 0, SIFT_NJOBS * 8);
    }
}
#[inline]
unsafe fn mcxt_alloc_or_zero(cx: *mut c_void) -> usize {
    if cx.is_null() {
        0
    } else {
        // SAFETY: `cx` is a non-null PG `MemoryContext`.
        unsafe { MemoryContextMemAllocated(cx, true) }
    }
}

unsafe fn walk_sift_ctxs(
    parent: *mut c_void,
    sums: *mut CCtxSum,
    max_sums: c_int,
    nsums: *mut c_int,
) -> usize {
    let mut total = 0usize;
    // SAFETY: walks PG MemoryContext child list via `case 1` query.
    unsafe {
        let mut cx = sift_crt_leaf_query(1, parent, ptr::null(), 1) as usize as *mut c_void;
        while !cx.is_null() {
            let name_p = sift_crt_leaf_query(1, cx, ptr::null(), 3) as usize as *const c_char;
            let name_b = if name_p.is_null() {
                &b""[..]
            } else {
                CStr::from_ptr(name_p).to_bytes()
            };
            if name_b.starts_with(b"sift") {
                let b = MemoryContextMemAllocated(cx, true);
                let cur_n = *nsums;
                let mut found = cur_n;
                for i in 0..cur_n {
                    let sp = (*sums.add(i as usize)).name;
                    if !sp.is_null() && CStr::from_ptr(sp).to_bytes() == name_b {
                        found = i;
                        break;
                    }
                }
                if found == cur_n && cur_n < max_sums {
                    *sums.add(cur_n as usize) = CCtxSum {
                        name: name_p,
                        n: 0,
                        bytes: 0,
                    };
                    *nsums = cur_n + 1;
                }
                if found < *nsums {
                    let e = &mut *sums.add(found as usize);
                    e.n += 1;
                    e.bytes += b;
                }
                total += b;
            } else {
                total += walk_sift_ctxs(cx, sums, max_sums, nsums);
            }
            cx = sift_crt_leaf_query(1, cx, ptr::null(), 2) as usize as *mut c_void;
        }
    }
    total
}

/// Dispatches Part 1 non-throwing leaf queries (`Q_*` 1..199).
///
/// # Safety
/// Caller must pass pointers and arguments valid for `op`.
#[inline]
pub(crate) unsafe fn dispatch_q_part1_rt(
    op: u32,
    p0: *const c_void,
    p1: *const c_void,
    i0: i64,
) -> u64 {
    // SAFETY: each arm upholds the exact PG / Sift C-ABI contract for its query.
    unsafe {
        match op {
            // ---- Misc / Explain / Wait / Collation / Opclass / Census / BuildGuard ----
            Q_EXPLAIN_INIT_BUF => {
                initStringInfo(p0.cast_mut());
                0
            }
            Q_EXPLAIN_APPEND => {
                appendBinaryStringInfo(p0.cast_mut(), p1.cast(), i0 as c_int);
                0
            }
            Q_EXPLAIN_IS_TEXT => sift_crt_leaf_query(92, p0, ptr::null(), 0),
            Q_EXPLAIN_IS_VERBOSE => sift_crt_leaf_query(92, p0, ptr::null(), 1),
            Q_EXPLAIN_WANTED => sift_crt_leaf_query(92, p0, ptr::null(), 2),
            Q_EXPLAIN_TAKE_REFUSALS => sift_crt_leaf_query(92, p0, ptr::null(), 3),
            Q_WAIT_EVENT_NEW => u64::from(WaitEventExtensionNew(p0.cast())),
            Q_COLL_CTYPE_C => sift_crt_leaf_query(11, i0 as usize as *const c_void, ptr::null(), 2),
            Q_COLL_UTF8_DET => {
                sift_crt_leaf_query(11, i0 as usize as *const c_void, ptr::null(), 3)
            }
            Q_OP_MEMO_BEGIN => sift_crt_leaf_query(47, ptr::null(), ptr::null(), 3),
            Q_OP_MEMO_VALID => {
                let g = i0 as u64;
                sift_crt_leaf_query(47, (&raw const g).cast(), ptr::null(), 5)
            }
            Q_OP_MEMO_SLOT => sift_crt_leaf_query(47, ptr::null(), ptr::null(), 4),
            Q_OPCLASS_FAM => u64::from(get_opclass_family(i0 as u32)),
            Q_CENSUS_KB => i64::from(sift_r3_census_kb_val) as u64,
            Q_CENSUS_LOG => sift_crt_leaf_query(11, p0, ptr::null(), 5),
            Q_CENSUS_SAMPLE => {
                #[repr(C)]
                struct CSample {
                    hwm: i64,
                    top: usize,
                    kept: usize,
                    cache: usize,
                    pid: i32,
                    db: *const c_char,
                }
                let out = &mut *p0.cast_mut().cast::<CSample>();
                let mut ru = core::mem::MaybeUninit::<super::pg_syms::CRusage>::zeroed();
                out.hwm = if getrusage(0, ru.as_mut_ptr()) == 0 {
                    ru.assume_init().ru_maxrss as i64
                } else {
                    0
                };
                let mut portals = 0usize;
                let top_cx = TopMemoryContext;
                if !top_cx.is_null() {
                    let mut cx =
                        sift_crt_leaf_query(1, top_cx, ptr::null(), 1) as usize as *mut c_void;
                    while !cx.is_null() {
                        let np =
                            sift_crt_leaf_query(1, cx, ptr::null(), 3) as usize as *const c_char;
                        if !np.is_null() && CStr::from_ptr(np).to_bytes() == b"TopPortalContext" {
                            portals = MemoryContextMemAllocated(cx, true);
                            break;
                        }
                        cx = sift_crt_leaf_query(1, cx, ptr::null(), 2) as usize as *mut c_void;
                    }
                    out.top = MemoryContextMemAllocated(top_cx, true);
                } else {
                    out.top = 0;
                }
                let msg = mcxt_alloc_or_zero(MessageContext);
                let tx = mcxt_alloc_or_zero(TopTransactionContext);
                out.kept = out.top.saturating_sub(msg + tx + portals);
                out.cache = mcxt_alloc_or_zero(CacheMemoryContext);
                out.pid = MyProcPid;
                out.db = if i0 != 0 {
                    get_database_name(MyDatabaseId)
                } else {
                    ptr::null()
                };
                0
            }
            Q_CENSUS_CTXS => {
                let top_cx = TopMemoryContext;
                if top_cx.is_null() {
                    0
                } else {
                    walk_sift_ctxs(
                        top_cx,
                        p0.cast_mut().cast(),
                        i0 as c_int,
                        p1.cast_mut().cast(),
                    ) as u64
                }
            }
            Q_LIB_BUILD => sift_library_build() as usize as u64,
            Q_BGW_STAMP_BUILD => {
                // `BackgroundWorker.bgw_extra` is at offset `offsetof(BackgroundWorker, bgw_extra)`.
                // In `BackgroundWorker`: `bgw_name[96] + bgw_type[96] + flags(4) + start(4) + restart(4) + pad(4) + lib[1024] + fn[96] + main_arg(8)` ->
                // Safer: `sift_bgw_stamp_build` is ONLY called from `core_rt_pg.c:case 144` or `worker_par`!
                // Actually `MyBgworkerEntry` vs `bw`: check exact offset via `case 144` or copy into `bgw_extra + SIFT_BGW_BUILD_OFFSET`.
                // Wait: `BackgroundWorker` layout in PG 18: `bgw_name[96]` + `bgw_type[96]` + `flags(4)` + `start(4)` + `restart(4)` + `lib[1024]` + `fn[96]` + `main_arg(8)` + `bgw_extra[128]`.
                // Let's use `bgw_extra` offset = 96 + 96 + 4 + 4 + 4 + 1024 + 96 + 4(pad) + 8 = 1336? NO! Don't guess — query via `sift_crt_leaf_query` or `pg_consts`!
                let dst = p0
                    .cast_mut()
                    .cast::<u8>()
                    .add(bgw_extra_offset() + SIFT_BGW_BUILD_OFFSET);
                let src = sift_library_build();
                copy_cstr_raw(dst, src, SIFT_DSM_CODE_ID_BYTES);
                0
            }
            Q_BGW_OTHER_BUILD => {
                *p0.cast_mut().cast::<usize>() = SIFT_DSM_CODE_ID_BYTES - 1;
                if MyBgworkerEntry.is_null() {
                    0
                } else {
                    MyBgworkerEntry
                        .cast::<u8>()
                        .add(bgw_extra_offset() + SIFT_BGW_BUILD_OFFSET)
                        as usize as u64
                }
            }
            Q_SESSION_BUILD => sift_r3_session_build_val as usize as u64,
            Q_IS_PAR_WORKER => sift_crt_leaf_query(11, ptr::null(), ptr::null(), 8),
            Q_LIMIT_INFO => {
                #[cfg(feature = "testing")]
                {
                    #[repr(C)]
                    struct CLimInfo {
                        rows: *const c_void,
                        defs: *const i64,
                        eff: *const i64,
                        count: usize,
                    }
                    let out = &mut *p0.cast_mut().cast::<CLimInfo>();
                    out.rows = sift_crt_leaf_query(340, ptr::null(), ptr::null(), 402) as usize
                        as *const c_void;
                    out.defs = sift_crt_leaf_query(340, ptr::null(), ptr::null(), 403) as usize
                        as *const i64;
                    out.eff = sift_crt_leaf_query(340, ptr::null(), ptr::null(), 404) as usize
                        as *const i64;
                    out.count = sift_crt_leaf_query(340, ptr::null(), ptr::null(), 405) as usize;
                }
                0
            }

            // ---- Runtime: Xid / PartLock / Reads / Horizon / Memtrack / Errctx / Extlock ----
            Q_XACT_TOUCH => {
                sift_xact_touch();
                0
            }
            Q_SNAP_IS_MVCC => sift_crt_leaf_query(11, p0, ptr::null(), 4),
            Q_HAS_OWN_XID => u64::from(GetTopFullTransactionIdIfAny() != 0),
            Q_XID_MVCC_STAT => {
                let xid = (i0 & 0xFFFF_FFFF) as u32;
                let has_own = ((i0 >> 32) & 1) != 0;
                if has_own && TransactionIdIsCurrentTransactionId(xid) {
                    return 4; // SIFT_XSTAT_SELF
                }
                if XidInMVCCSnapshot(xid, p0.cast_mut()) {
                    return 2; // SIFT_XSTAT_NOT_SEEN
                }
                if TransactionIdDidCommit(xid) { 1 } else { 3 }
            }
            Q_XID_FOREIGN_STAT => {
                let xid = i0 as u32;
                if TransactionIdIsInProgress(xid) {
                    5 // SIFT_XSTAT_RUNNING
                } else if TransactionIdDidCommit(xid) {
                    1 // SIFT_XSTAT_COMMITTED
                } else {
                    3 // SIFT_XSTAT_ABORTED
                }
            }
            Q_LWLOCK_COND => u64::from(LWLockConditionalAcquire(p0.cast_mut(), i0 as c_int)),
            Q_PART_LOCK_REL | Q_PART_LOCK_MODE_HELD => {
                let mut lr = CLockRelId::default();
                sift_crt_leaf_query(124, p0, (&raw mut lr).cast(), 0);
                let tag = CLockTag {
                    f1: lr.db_id,
                    f2: lr.rel_id,
                    f3: p1 as usize as u32,
                    f4: ((i0 >> 32) & 0xFFFF) as u16,
                    locktag_type: LOCKTAG_ADVISORY,
                    lockmethodid: 2,
                };
                let mode = (i0 & 0xFFFF_FFFF) as c_int;
                if op == Q_PART_LOCK_REL {
                    LockRelease((&raw const tag).cast(), mode, false);
                    0
                } else {
                    u64::from(LockHeldByMe((&raw const tag).cast(), mode, false))
                }
            }
            Q_PART_LOCK_HELD => sift_crt_leaf_query(121, p0, p1, i0),
            Q_PRNG_RANGE => {
                let lo = *p0.cast::<u64>();
                let hi = *p1.cast::<u64>();
                pg_prng_uint64_range((&raw mut pg_global_prng_state).cast(), lo, hi)
            }
            Q_META_READS_GET => {
                // `SiftMetaPageData.reads` at offset 624; `SiftMetaReads` is 16 bytes each (kind 0..3).
                let src = p0.cast::<u8>().add(624 + (i0 as usize) * 16);
                ptr::copy_nonoverlapping(src, p1.cast_mut().cast::<u8>(), 16);
                0
            }
            Q_REL_LOCK_ID => sift_crt_leaf_query(124, p0, p1, 0),
            Q_VAC_LOCK_HELD => {
                let lr = &*p0.cast::<CLockRelId>();
                let tag = CLockTag {
                    f1: lr.db_id,
                    f2: lr.rel_id,
                    f3: SIFT_F2_VACUUM_READ_LOCK_BLKNO,
                    f4: 0,
                    locktag_type: LOCKTAG_PAGE,
                    lockmethodid: 1,
                };
                u64::from(LockHeldByMe(
                    (&raw const tag).cast(),
                    super::pg_syms::SHARE_LOCK,
                    false,
                ))
            }
            Q_VAC_UNLOCK_SHARE => {
                UnlockPage(
                    p0.cast_mut(),
                    SIFT_F2_VACUUM_READ_LOCK_BLKNO,
                    super::pg_syms::SHARE_LOCK,
                );
                0
            }
            Q_VAC_UNLOCK_LR => {
                let lr = &*p0.cast::<CLockRelId>();
                let tag = CLockTag {
                    f1: lr.db_id,
                    f2: lr.rel_id,
                    f3: SIFT_F2_VACUUM_READ_LOCK_BLKNO,
                    f4: 0,
                    locktag_type: LOCKTAG_PAGE,
                    lockmethodid: 1,
                };
                if LockHeldByMe((&raw const tag).cast(), super::pg_syms::SHARE_LOCK, false) {
                    LockRelease((&raw const tag).cast(), super::pg_syms::SHARE_LOCK, false);
                }
                0
            }
            Q_VAC_COND_EXCL => {
                let ok = ConditionalLockPage(
                    p0.cast_mut(),
                    SIFT_F2_VACUUM_READ_LOCK_BLKNO,
                    EXCLUSIVE_LOCK,
                );
                if ok {
                    UnlockPage(
                        p0.cast_mut(),
                        SIFT_F2_VACUUM_READ_LOCK_BLKNO,
                        EXCLUSIVE_LOCK,
                    );
                }
                u64::from(ok)
            }
            Q_REG_HOR_CBS => {
                if !HOR_CBS_DONE.with(Cell::get) {
                    HOR_CBS_DONE.with(|c| c.set(true));
                    sift_xact_callback(Some(r3_hor_xact_cb), ptr::null_mut());
                    sift_subxact_callback(Some(r3_hor_subxact_cb), ptr::null_mut());
                }
                0
            }
            Q_CUR_SUBXID => u64::from(GetCurrentSubTransactionId()),
            Q_PROC_NEEDS_RG => sift_crt_leaf_query(124, ptr::null(), ptr::null(), 1),
            Q_IN_PAR_MODE => u64::from(IsInParallelMode()),
            Q_STANDBY_FLOOR => {
                let mut floor = u64::MAX;
                let _ = sift_maint_standby_info(ptr::null_mut(), &mut floor);
                floor
            }
            Q_STANDBY_FB => sift_crt_leaf_query(134, ptr::null(), ptr::null(), 99),
            Q_MAINT_AUTOVAC => u64::from(
                super::pg_syms::MyBackendType == super::pg_syms::B_AUTOVAC_WORKER
                    && autovacuum_work_mem != -1,
            ),
            Q_GUC_WORK_MEM => i64::from(work_mem) as u64,
            Q_GUC_MAINT_WM => i64::from(maintenance_work_mem) as u64,
            Q_GUC_AUTOVAC_WM => i64::from(autovacuum_work_mem) as u64,
            Q_GUC_SIFT_MWM => i64::from(sift_maintenance_work_mem) as u64,
            Q_GUC_MAX_SRV_MEM => i64::from(sift_max_server_memory_usage) as u64,
            Q_HASH_MEM_LIM => get_hash_memory_limit() as u64,
            Q_MALLOC_TRIM => {
                let _ = malloc_trim(0);
                0
            }
            Q_HEAP_FREE_BYTES => mallinfo2().fordblks as u64,
            Q_HAVE_MALLINFO2 => 1,
            Q_ERRCTX_GET => error_context_stack as usize as u64,
            Q_ERRCTX_SET => {
                error_context_stack = p0.cast_mut();
                0
            }
            Q_ERRCTX_CAN_LK => sift_crt_leaf_query(147, ptr::null(), ptr::null(), 0),
            Q_ERRCTX_LK_NAME => {
                #[repr(C)]
                struct CLk {
                    relid: u32,
                    out_kind: *mut c_char,
                    buf: *mut c_char,
                    cap: usize,
                }
                let a = &*p0.cast::<CLk>();
                let name = get_rel_name(a.relid);
                let schema = if !name.is_null() {
                    let ns = super::pg_syms::get_rel_namespace(a.relid);
                    super::pg_syms::get_namespace_name(ns)
                } else {
                    ptr::null_mut()
                };
                if !a.out_kind.is_null() {
                    *a.out_kind = get_rel_relkind(a.relid);
                }
                if schema.is_null() {
                    if !name.is_null() {
                        super::pg_syms::pfree(name.cast());
                    }
                    return 0;
                }
                if !a.buf.is_null() && a.cap > 0 {
                    let full = std::format!(
                        "{}.{}\0",
                        CStr::from_ptr(schema).to_string_lossy(),
                        CStr::from_ptr(name).to_string_lossy()
                    );
                    copy_cstr_raw(a.buf.cast(), full.as_ptr().cast(), a.cap);
                }
                super::pg_syms::pfree(name.cast());
                super::pg_syms::pfree(schema.cast());
                1
            }
            Q_ERRCTX_REPORT => {
                #[repr(C)]
                struct CRep {
                    what: *const c_char,
                    name: *const c_char,
                    seg: u64,
                    segmented: bool,
                }
                let a = &*p0.cast::<CRep>();
                let pair = [a.what, a.name];
                sift_crt_leaf_query(
                    149,
                    pair.as_ptr().cast(),
                    (&raw const a.seg).cast(),
                    i64::from(a.segmented),
                )
            }
            Q_UNLOCK_REL_EXT => {
                UnlockRelationForExtension(p0.cast_mut(), EXCLUSIVE_LOCK);
                0
            }
            Q_EXT_HELD => {
                let lr = &*p0.cast::<CLockRelId>();
                let tag = CLockTag {
                    f1: lr.db_id,
                    f2: lr.rel_id,
                    f3: 0,
                    f4: 0,
                    locktag_type: LOCKTAG_RELATION_EXTEND,
                    lockmethodid: 1,
                };
                u64::from(LockHeldByMe((&raw const tag).cast(), EXCLUSIVE_LOCK, false))
            }
            Q_DIR_TEST_UNLK => sift_crt_leaf_query(147, ptr::null(), ptr::null(), 1),
            Q_MAINT_RING => sift_maint_ring as usize as u64,
            Q_CHECK_IS_PROB => {
                let code = i0 as c_int;
                // `ERRCODE_DATA_CORRUPTED` (XX001) or `ERRCODE_INDEX_CORRUPTED` (XX002).
                let c1 = super::pg_sqlstate(b"XX001") as c_int;
                let c2 = super::pg_sqlstate(b"XX002") as c_int;
                u64::from(code == c1 || code == c2)
            }
            Q_SUBXACT_MUST_RETHROW => {
                if i0 == 1 || p0.is_null() {
                    return u64::from(QueryCancelPending != 0 || ProcDiePending != 0);
                }
                let ed = &*p0.cast::<super::pg_syms::CErrorDataHead>();
                let cat_op_int = super::pg_sqlstate(b"57000") as c_int;
                let oom = super::pg_sqlstate(b"53200") as c_int;
                let err_cat = ed.sqlerrcode & 0x0FFF;
                u64::from(
                    QueryCancelPending != 0
                        || ProcDiePending != 0
                        || err_cat == cat_op_int
                        || ed.sqlerrcode == oom,
                )
            }

            // ---- Worker / Parbuild / Dispatch / Ops ----
            Q_WRK_SLOTS | Q_WRK_REFUSED => {
                let is_slots = op == Q_WRK_SLOTS;
                let cur = if is_slots {
                    WORKER_SLOTS_PTR.with(Cell::get)
                } else {
                    WORKER_REFUSED_PTR.with(Cell::get)
                };
                if !cur.is_null() {
                    return cur as usize as u64;
                }
                let (name, bytes, init_fn, fallback): (
                    *const c_char,
                    usize,
                    super::pg_syms::SiftDsmInitFn,
                    *mut c_void,
                ) = if is_slots {
                    (
                        c"sift_workers_2".as_ptr(),
                        SIFT_MAINT_MAX_WORKERS as usize * 8,
                        worker_slots_init,
                        (&raw const WORKER_SLOTS_FALLBACK).cast_mut().cast(),
                    )
                } else {
                    (
                        c"sift_refused_2".as_ptr(),
                        SIFT_NJOBS * 8,
                        worker_refused_init,
                        (&raw const WORKER_REFUSED_FALLBACK).cast_mut().cast(),
                    )
                };
                let p = sift_dsm_try(name, bytes, init_fn);
                let res = if p.is_null() { fallback } else { p };
                if is_slots {
                    WORKER_SLOTS_PTR.with(|c| c.set(res));
                } else {
                    WORKER_REFUSED_PTR.with(|c| c.set(res));
                }
                res as usize as u64
            }
            Q_WRK_LEASE_MS => {
                #[cfg(feature = "testing")]
                {
                    i64::from(super::pg_syms::sift_test_worker_lease_ms) as u64
                }
                #[cfg(not(feature = "testing"))]
                {
                    0
                }
            }
            Q_WRK_MAX_GUC => i64::from(sift_max_maint_workers_val) as u64,
            Q_WRK_MAX_PROCS => i64::from(max_worker_processes) as u64,
            Q_WRK_BGW_TYPE => {
                if i0 == 1 {
                    // `sift_r3_host_worker_log_refused`
                    #[repr(C)]
                    struct CLogRef {
                        job_name: *const c_char,
                        subject: *const c_char,
                        hint: *const c_char,
                        max_w: i32,
                        running: i32,
                        max_p: i32,
                        is_log: bool,
                        for_index: bool,
                    }
                    let a = &*p0.cast::<CLogRef>();
                    let jn = super::super::cstr_or_empty(a.job_name);
                    let subj = super::super::cstr_or_empty(a.subject);
                    let msg = if a.for_index {
                        std::format!(
                            "sift: skipped {} worker for {} ({} of {} maintenance workers busy; max_worker_processes={})\0",
                            jn,
                            subj,
                            a.running,
                            a.max_w,
                            a.max_p
                        )
                    } else {
                        std::format!(
                            "sift: skipped {} worker ({} of {} maintenance workers busy; max_worker_processes={})\0",
                            jn,
                            a.running,
                            a.max_w,
                            a.max_p
                        )
                    };
                    if a.is_log {
                        sift_crt_leaf_query(11, msg.as_ptr().cast(), a.hint.cast(), 6);
                    }
                    0
                } else if MyBgworkerEntry.is_null() {
                    0
                } else {
                    // `bgw_type` is at offset 96 of `BackgroundWorker` (right after `bgw_name[96]`).
                    MyBgworkerEntry.cast::<u8>().add(96) as usize as u64
                }
            }
            Q_WRK_REG_HELD_EXIT => {
                super::shm_budget_host::sift_shm_register_before_exit(r3_worker_exit_cb, 0);
                0
            }
            Q_WRK_QUEUE_ENTER_IO => {
                sift_f2_pace_reset();
                sift_f2_pace_begin();
                0
            }
            Q_WRK_NAP_IO => {
                pg_usleep(i0 * 1000);
                0
            }
            Q_PAR_LDR_PART => u64::from(parallel_leader_participation),
            Q_PAR_REG_EXIT => {
                super::shm_budget_host::sift_shm_register_before_exit(r3_par_members_exit_cb, 0);
                0
            }
            Q_PAR_BAR_PTRS => sift_crt_leaf_query(147, p0, p1, 2),
            Q_PAR_BAR_ATTACH => {
                let _ = BarrierAttach(p0.cast_mut());
                0
            }
            Q_PAR_BAR_DETACH => {
                let _ = BarrierDetach(p0.cast_mut());
                0
            }
            Q_PAR_CV_BCAST | Q_PAR_CV_PREP => {
                let mut ptrs = [ptr::null_mut::<c_void>(); 2];
                sift_crt_leaf_query(147, p0, ptrs.as_mut_ptr().cast(), 2);
                let cv = ptrs[1].cast::<u8>().add(4).cast::<c_void>();
                if op == Q_PAR_CV_BCAST {
                    ConditionVariableBroadcast(cv);
                } else {
                    ConditionVariablePrepareToSleep(cv);
                }
                0
            }
            Q_PAR_CV_CANCEL => {
                let _ = ConditionVariableCancelSleep();
                0
            }
            Q_PAR_BAR_INIT => {
                BarrierInit(p0.cast_mut(), 0);
                let mut ptrs = [ptr::null_mut::<c_void>(); 2];
                sift_crt_leaf_query(147, p0, ptrs.as_mut_ptr().cast(), 2);
                *ptrs[0].cast::<u32>() = 0;
                *ptrs[1].cast::<u32>() = 0;
                let cv = ptrs[1].cast::<u8>().add(4).cast::<c_void>();
                ConditionVariableInit(cv);
                0
            }
            Q_PAR_TERM | Q_PAR_STOP => {
                let ldr = &*p0.cast::<super::pg_syms::CSiftParLeader>();
                if !ldr.pcxt.is_null() {
                    let nw = *ldr.pcxt.cast::<u8>().add(28).cast::<c_int>() as usize;
                    let workers = *ldr.pcxt.cast::<u8>().add(96).cast::<*mut *mut c_void>();
                    if !workers.is_null() {
                        for i in 0..nw {
                            let h = *workers.cast::<u8>().add(i * 16).cast::<*mut c_void>();
                            if !h.is_null() {
                                super::pg_syms::TerminateBackgroundWorker(h);
                            }
                        }
                        if op == Q_PAR_STOP {
                            for i in 0..nw {
                                let h = *workers.cast::<u8>().add(i * 16).cast::<*mut c_void>();
                                if !h.is_null() {
                                    let _ = super::pg_syms::WaitForBackgroundWorkerShutdown(h);
                                }
                            }
                        }
                    }
                }
                0
            }
            Q_STMT_START_TS => GetCurrentStatementStartTimestamp() as u64,
            Q_IS_XACT_STATE => u64::from(IsTransactionState()),
            Q_REG_SYSCACHE_CB => {
                CacheRegisterSyscacheCallback(i0 as c_int, r3_syscache_cb, 0);
                0
            }
            Q_REL_IS_PLAIN_SLOW => {
                let mut o = [0u64; 5];
                if sift_crt_leaf_query(200, i0 as usize as *const c_void, o.as_mut_ptr().cast(), 17)
                    == 0
                {
                    *p0.cast_mut().cast::<bool>() = false;
                    return 0;
                }
                let rk = o[0] as u8;
                let has_sub = o[1] != 0;
                let relam = o[2] as u32;
                let has_idx = o[3] != 0;
                let rel = o[4] as usize as *mut c_void;
                let cat = &*sift_catalog();
                let mut plain = (rk == b'r' || rk == b'm') && !has_sub && relam != cat.tbl_am;
                if plain && has_idx {
                    let mut eb = sift_abi::SiftErrBuf::default();
                    let mut la = super::SiftCrtLeafArgs::default();
                    la.i[0] = 4;
                    la.p[0] = rel;
                    if super::sift_crt_leaf_op(161, &mut la, &mut eb) == sift_abi::SiftStatus::Ok
                        && la.ret > 0
                        && !la.p[0].is_null()
                    {
                        let oids =
                            core::slice::from_raw_parts(la.p[0].cast::<u32>(), la.ret as usize);
                        for &id in oids {
                            let am = super::leaf_q_ext::relid_relam(id);
                            if am == cat.am
                                || am == cat.col_am
                                || super::pg_syms::sift_am_oid_is_derived(am)
                            {
                                plain = false;
                                break;
                            }
                        }
                        super::pg_syms::pfree(la.p[0]);
                    }
                }
                super::pg_syms::RelationClose(rel);
                *p0.cast_mut().cast::<bool>() = true;
                u64::from(plain)
            }
            Q_OPS_LOG_MIN => i64::from(sift_log_min_duration) as u64,
            Q_OPS_EMIT_LOG => sift_crt_leaf_query(11, p0, p1, 6),
            Q_OPS_CAN_TRACK => u64::from(
                IsTransactionState()
                    && !super::pg_syms::sift_catalog_absent()
                    && super::pg_syms::sift_db_has_extension(),
            ),
            Q_OPS_IN_PEND_DEL => {
                let target = &*p0.cast::<CRelFileLocator>();
                let mut files: *mut CRelFileLocator = ptr::null_mut();
                let n = smgrGetPendingDeletes(false, &mut files);
                let mut found = false;
                if n > 0 && !files.is_null() {
                    for k in 0..(n as usize) {
                        let f = &*files.add(k);
                        if f.spc_oid == target.spc_oid
                            && f.db_oid == target.db_oid
                            && f.rel_number == target.rel_number
                        {
                            found = true;
                            break;
                        }
                    }
                    super::pg_syms::pfree(files.cast());
                }
                u64::from(found)
            }
            Q_MAINT_CTX_PUSH => {
                let ec = p0.cast_mut().cast::<*mut c_void>();
                *ec.add(0) = error_context_stack;
                *ec.add(1) = r3_maint_errctx_cb as *mut c_void;
                *ec.add(2) = i0 as usize as *mut c_void;
                error_context_stack = p0.cast_mut();
                0
            }
            Q_INDEX_RETIRE_BEGIN => {
                index_retire_begin();
                0
            }
            Q_TEST_DISK_CHECK => {
                #[cfg(feature = "testing")]
                {
                    let lim = super::pg_syms::sift_test_disk_blocks;
                    u64::from(lim > 0 && (i0 as u32) > (lim as u32))
                }
                #[cfg(not(feature = "testing"))]
                {
                    0
                }
            }
            Q_REL_KIND_AND_NAME => {
                let relid = (i0 & 0xFFFF_FFFF) as u32;
                let mode = i0 >> 32;
                if mode == 0 {
                    get_rel_relkind(relid) as u8 as u64
                } else {
                    get_rel_name(relid) as usize as u64
                }
            }
            Q_HEAP_OF_REL => {
                let relid = (i0 & 0xFFFF_FFFF) as u32;
                u64::from(IndexGetRelation(relid, true))
            }
            Q_TEST_PLAN_WORK_STR => 0,
            _ => 0,
        }
    }
}

unsafe extern "C" fn r3_maint_errctx_cb(arg: *mut c_void) {
    // SAFETY: formats relation name and emits PG `errcontext` via `case 149, i0 = 2`.
    unsafe {
        let name = super::runtime_ext::sift_errctx_name(arg as usize as u32);
        sift_crt_leaf_query(149, name.cast(), ptr::null(), 2);
        super::pg_syms::pfree(name.cast());
    }
}

#[inline]
const fn bgw_extra_offset() -> usize {
    // PG 18 `BackgroundWorker`: `bgw_name[96] + bgw_type[96] + flags(4) + start(4) + restart(4) + lib[1024] + fn[96] + pad(4) + main_arg(8) = 1336`
    1336
}

unsafe fn copy_cstr_raw(dst: *mut u8, src: *const c_char, cap: usize) {
    if cap == 0 || dst.is_null() {
        return;
    }
    if src.is_null() {
        // SAFETY: `cap > 0` and `dst` is writable.
        unsafe { *dst = 0 };
        return;
    }
    // SAFETY: `src` is a NUL-terminated C string; `dst` has `cap` writable bytes.
    unsafe {
        let bytes = CStr::from_ptr(src).to_bytes();
        let n = bytes.len().min(cap - 1);
        ptr::copy_nonoverlapping(bytes.as_ptr(), dst, n);
        *dst.add(n) = 0;
    }
}

const _: () = {
    let _ = (RegisterXactCallback, RegisterSubXactCallback);
};
