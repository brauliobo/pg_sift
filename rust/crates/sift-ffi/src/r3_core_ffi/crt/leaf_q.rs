//! Part 1 non-throwing leaf query dispatcher (`Q_*` 1..199).
//!
//! Routes direct PG-exported functions/globals straight from Rust and
//! delegates PG struct/macro queries to `sift_crt_leaf_query` in `core_rt_pg.c`.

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
    sift_dsm_try, sift_f1_table_inspect_ops, sift_f2_inspect_ops, sift_f2_pace_pages,
    sift_format_version, sift_format_write_ceiling, sift_library_build, sift_log_min_duration,
    sift_maint_ring, sift_maint_standby_info, sift_maintenance_work_mem,
    sift_max_maint_workers_val, sift_max_server_memory_usage, sift_new_format_journal,
    sift_page_init_data, sift_page_set_used, sift_phase_visit, sift_r3_census_kb_val,
    sift_r3_session_build_val, sift_tbl_is_table, smgrGetPendingDeletes, work_mem,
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

const PROGRESS_TOTAL: usize = 4096 + 256 * 2048;
const SIFT_MAINT_LOCK_BLKNO: u32 = 0;
const SIFT_F2_VACUUM_READ_LOCK_BLKNO: u32 = 0xFFFF_F804;
const SIFT_NJOBS: usize = 10;

// PG locktag constants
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
    static PROG_HOOKS_DONE: Cell<bool> = const { Cell::new(false) };
    static HOR_CBS_DONE: Cell<bool> = const { Cell::new(false) };
}

unsafe extern "C" fn progress_dsm_init(ptr: *mut c_void, _arg: *mut c_void) {
    // SAFETY: zeroes `R3Progress` (4096 + 256*2048 bytes) and initializes header/slot spinlocks and epoch.
    unsafe {
        ptr::write_bytes(ptr.cast::<u8>(), 0, PROGRESS_TOTAL);
        let now = super::sift_r3_host_now_us();
        *ptr.cast::<i64>() = now;
        // `header.data.lock` is at offset 8; `slots[i].data.lock` is at 4096 + i*2048.
        sift_crt_leaf_query(200, ptr.cast::<u8>().add(8).cast(), ptr::null(), 0);
        for i in 0..256usize {
            sift_crt_leaf_query(
                200,
                ptr.cast::<u8>().add(4096 + i * 2048).cast(),
                ptr::null(),
                0,
            );
        }
    }
}

unsafe extern "C" fn worker_slots_init(ptr: *mut c_void, _arg: *mut c_void) {
    // SAFETY: zeroes 256 atomic u64 claim slots.
    unsafe {
        ptr::write_bytes(ptr.cast::<u8>(), 0, SIFT_MAINT_MAX_WORKERS as usize * 8);
    }
}

unsafe extern "C" fn worker_refused_init(ptr: *mut c_void, _arg: *mut c_void) {
    // SAFETY: zeroes 16 atomic u64 refused timestamps.
    unsafe {
        ptr::write_bytes(ptr.cast::<u8>(), 0, SIFT_NJOBS * 8);
    }
}

#[cfg(feature = "testing")]
unsafe fn record_phase_visit(which: usize) {
    use std::sync::OnceLock;
    const NAMES: [&[u8]; 29] = [
        b"release_grant.visits",
        b"tracking_slot.visits",
        b"release_container_slot.visits",
        b"mark_children.visits",
        b"resolve_pending_resets_slow.visits",
        b"register_container.visits",
        b"container_lookup.visits",
        b"container_reserve.visits",
        b"find_any_tracked_entry.visits",
        b"claim.visits",
        b"snapshot.visits",
        b"progress_visit.visits",
        b"publish.visits",
        b"progress_exit.visits",
        b"progress_subxact.visits",
        b"transition.visits",
        b"progress_build_unit.visits",
        b"progress_enter.visits",
        b"record_value.visits",
        b"progress_finish.visits",
        b"limit_defaults.visits",
        b"resource_bounds.visits",
        b"sample_rows.visits",
        b"progress_sum.visits",
        b"report_row.visits",
        b"resource_usage.visits",
        b"progress_explain.visits",
        b"progress_rows.visits",
        b"object_access.visits",
    ];
    static MAP: OnceLock<[usize; 29]> = OnceLock::new();
    if which >= NAMES.len() {
        return;
    }
    let map = MAP.get_or_init(|| {
        let mut out = [usize::MAX; 29];
        // SAFETY: reads static `sift_resources` table via `case 15`.
        unsafe {
            let n = sift_crt_leaf_query(15, ptr::null(), ptr::null(), 1) as usize;
            let res = sift_crt_leaf_query(15, ptr::null(), ptr::null(), 6) as usize
                as *const super::cache_prog::CSiftResource;
            if !res.is_null() {
                for i in 0..n {
                    let id_p = (*res.add(i)).id;
                    if id_p.is_null() {
                        continue;
                    }
                    let id_b = CStr::from_ptr(id_p).to_bytes();
                    for (k, &want) in NAMES.iter().enumerate() {
                        if out[k] == usize::MAX && id_b == want {
                            out[k] = i;
                        }
                    }
                }
            }
        }
        out
    });
    let rid = map[which];
    if rid < 4096 {
        // SAFETY: `sift_backend_visits` is backend-local and indexed by `SiftResourceId < SIFT_RESOURCE_COUNT`.
        unsafe {
            super::pg_syms::sift_backend_visits[rid] =
                super::pg_syms::sift_backend_visits[rid].wrapping_add(1);
        }
    }
}

pub(crate) unsafe fn dispatch_q_part1(
    op: u32,
    p0: *const c_void,
    p1: *const c_void,
    i0: i64,
) -> u64 {
    // SAFETY: each arm upholds the exact PG / Sift C-ABI contract for its query.
    unsafe {
        match op {
            // ---- MemoryContext & Cache ----
            Q_MCXT_PARENT => {
                if i0 != 0 {
                    TopMemoryContext as usize as u64
                } else {
                    sift_crt_leaf_query(1, p0, ptr::null(), 0)
                }
            }
            Q_MCXT_FIRSTCHILD => sift_crt_leaf_query(1, p0, ptr::null(), 1),
            Q_MCXT_NEXTCHILD => sift_crt_leaf_query(1, p0, ptr::null(), 2),
            Q_MCXT_SET_PARENT => {
                MemoryContextSetParent(p0.cast_mut(), p1.cast_mut());
                0
            }
            Q_MCXT_DELETE => {
                MemoryContextDelete(p0.cast_mut());
                0
            }
            Q_MCXT_RESET => {
                MemoryContextReset(p0.cast_mut());
                0
            }
            Q_MCXT_REG_CB => {
                MemoryContextRegisterResetCallback(p0.cast_mut(), p1.cast_mut());
                0
            }
            Q_MCXT_ALLOC_NOOOM => {
                MemoryContextAllocExtended(p0.cast_mut(), i0 as usize, 0x02) as usize as u64
            }
            Q_MCXT_SWITCH => sift_crt_leaf_query(1, p0, ptr::null(), 4),
            Q_HASH_DESTROY => {
                hash_destroy(p0.cast_mut());
                0
            }
            Q_CACHE_STEP_LOOKUP => sift_crt_leaf_query(11, ptr::null(), ptr::null(), 0),
            Q_CACHE_GUC_KB => i64::from(sift_backend_cache_kb) as u64,
            Q_CACHE_MAX_CONNS => i64::from(MaxConnections) as u64,
            Q_CACHE_STRESS | Q_PROG_TEST_OFF => {
                #[cfg(feature = "testing")]
                {
                    u64::from(if op == Q_CACHE_STRESS {
                        super::pg_syms::sift_cache_stress
                    } else {
                        super::pg_syms::sift_test_progress_off
                    })
                }
                #[cfg(not(feature = "testing"))]
                {
                    0
                }
            }

            // ---- Progress & Bounds ----
            Q_PROG_PHASE_COUNT => sift_crt_leaf_query(15, ptr::null(), ptr::null(), 0),
            Q_PROG_RES_COUNT => sift_crt_leaf_query(15, ptr::null(), ptr::null(), 1),
            Q_PROG_SLOTS_LIMIT => sift_crt_leaf_query(15, ptr::null(), ptr::null(), 2),
            Q_MY_DB => u64::from(MyDatabaseId),
            Q_PROG_MUTANT1 => sift_crt_leaf_query(20, ptr::null(), ptr::null(), 0),
            Q_PROG_NOTICES_ON => sift_crt_leaf_query(11, ptr::null(), ptr::null(), 1),
            Q_PROG_PHASE_OP => {
                let phases = sift_crt_leaf_query(15, ptr::null(), ptr::null(), 5) as usize
                    as *const super::cache_prog::CSiftPhase;
                let n = sift_crt_leaf_query(15, ptr::null(), ptr::null(), 0) as i64;
                if i0 >= 0 && i0 < n && !phases.is_null() {
                    (*phases.add(i0 as usize)).operation as usize as u64
                } else {
                    0
                }
            }
            Q_PROG_AM_OP => {
                let am = i0 as u32;
                let cat = sift_catalog();
                let s = if !cat.is_null() && am == (*cat).col_am {
                    c"col".as_ptr()
                } else if !cat.is_null() && am == (*cat).am {
                    c"bm25".as_ptr()
                } else if !cat.is_null() && am == (*cat).tbl_am {
                    c"table".as_ptr()
                } else {
                    c"sift".as_ptr()
                };
                s as usize as u64
            }
            Q_PROG_RES_PHASE => {
                let res = sift_crt_leaf_query(15, ptr::null(), ptr::null(), 6) as usize
                    as *const super::cache_prog::CSiftResource;
                let n = sift_crt_leaf_query(15, ptr::null(), ptr::null(), 1) as i64;
                if i0 >= 0 && i0 < n && !res.is_null() {
                    i64::from((*res.add(i0 as usize)).phase) as u64
                } else {
                    (-1i64) as u64
                }
            }
            Q_PROG_TABLE_TRY => sift_dsm_try(
                c"sift_progress_3".as_ptr(),
                PROGRESS_TOTAL,
                progress_dsm_init,
            ) as usize as u64,
            Q_PROG_TABLE_FIND => {
                sift_dsm_find(c"sift_progress_3".as_ptr(), p0.cast_mut().cast()) as usize as u64
            }
            Q_PROG_REG_HOOKS => {
                if !PROG_HOOKS_DONE.with(Cell::get) {
                    PROG_HOOKS_DONE.with(|c| c.set(true));
                    super::shm_budget_host::sift_shm_register_before_exit(r3_prog_exit_cb, 0);
                    sift_xact_callback(Some(r3_prog_xact_cb), ptr::null_mut());
                    sift_subxact_callback(Some(r3_prog_subxact_cb), ptr::null_mut());
                }
                0
            }
            Q_PROG_READ_IO => sift_crt_leaf_query(28, p0, p1, 0),
            Q_PROG_REL_START => {
                let mut raw = [0u8; 16 + 64];
                sift_crt_leaf_query(29, p0, raw.as_mut_ptr().cast(), 0);
                let u = core::slice::from_raw_parts(raw.as_ptr().cast::<u32>(), 4);
                let out = &mut *p1
                    .cast_mut()
                    .cast::<crate::r3_core_ffi::progress::CRelStartInfo>();
                out.db = MyDatabaseId;
                out.role = GetUserId();
                out.session = GetSessionUserId();
                out.rel = u[0];
                out.heap = u[1];
                out.file = u[2];
                out.leader = MyProcPid;
                out.proc_num = super::pg_syms::MyProcNumber;
                out.leader_start = super::pg_syms::MyStartTimestamp;
                out.am = u[3];
                ptr::copy_nonoverlapping(raw.as_ptr().add(16).cast(), out.name.as_mut_ptr(), 64);
                0
            }
            Q_PROG_REL_NAME_AM => {
                let mut raw = [0u8; 16 + 64];
                sift_crt_leaf_query(29, p0, raw.as_mut_ptr().cast(), 0);
                let u = core::slice::from_raw_parts(raw.as_ptr().cast::<u32>(), 4);
                if !p1.is_null() {
                    ptr::copy_nonoverlapping(raw.as_ptr().add(16), p1.cast_mut().cast(), 64);
                }
                let am_out = i0 as usize as *mut u32;
                if !am_out.is_null() {
                    *am_out = u[3];
                }
                0
            }
            Q_PHASE_VISIT => {
                #[cfg(feature = "testing")]
                {
                    record_phase_visit(i0 as usize);
                }
                0
            }
            Q_DSM_CODE_ID => sift_dsm_code_id() as usize as u64,
            Q_WAIT_EVENT_NAME => pgstat_get_wait_event(i0 as u32) as usize as u64,
            Q_PHASES_PTR => sift_crt_leaf_query(15, ptr::null(), ptr::null(), 5),
            Q_RESOURCES_PTR => sift_crt_leaf_query(15, ptr::null(), ptr::null(), 6),
            Q_RES_LABELS_PTR => sift_crt_leaf_query(15, ptr::null(), ptr::null(), 7),
            Q_BOUNDS_VER => sift_crt_leaf_query(15, ptr::null(), ptr::null(), 3),
            Q_BOUNDS_DIGEST => sift_crt_leaf_query(15, ptr::null(), ptr::null(), 4),
            Q_USER_IDS => match i0 {
                0 => u64::from(GetUserId()),
                1 => u64::from(GetSessionUserId()),
                _ => u64::from(GetOuterUserId()),
            },
            Q_PROG_TEST_GATE => {
                #[cfg(feature = "testing")]
                {
                    i64::from(super::pg_syms::sift_test_progress_gate) as u64
                }
                #[cfg(not(feature = "testing"))]
                {
                    0
                }
            }
            Q_PROG_CLOSE_REL => {
                relation_close(p0.cast_mut(), ACCESS_SHARE_LOCK);
                0
            }
            Q_PROG_CONSTS => match i0 {
                0 => sift_crt_leaf_query(15, ptr::null(), ptr::null(), 8),
                _ => sift_crt_leaf_query(15, ptr::null(), ptr::null(), 9),
            },
            Q_MAY_READ_STATS => u64::from(super::pg_syms::has_privs_of_role(
                GetUserId(),
                ROLE_PG_READ_ALL_STATS,
            )),

            // ---- IO: Verify / Sortruns / MetaPeek / Writer / Reader ----
            Q_BMS_NEXT => i64::from(bms_next_member(p0, i0 as c_int)) as u64,
            Q_VERIFY_REL_VIEW => {
                sift_dir_free(p1.cast_mut());
                UnlockPage(
                    p0.cast_mut(),
                    SIFT_MAINT_LOCK_BLKNO,
                    super::pg_syms::SHARE_LOCK,
                );
                0
            }
            Q_VERIFY_DIR_FREE => {
                sift_dir_free(p0.cast_mut());
                0
            }
            Q_VERIFY_SNAP_INFO => {
                let mut o = [0u64; 5];
                sift_crt_leaf_query(43, p0, o.as_mut_ptr().cast(), 0);
                #[repr(C)]
                struct CSnapOut {
                    segs: *const c_void,
                    nsegs: i32,
                    nchain: i32,
                    chain: *const u32,
                    version: u32,
                    hwm: u32,
                    next_gen: u64,
                }
                let out = &mut *p1.cast_mut().cast::<CSnapOut>();
                out.segs = o[0] as usize as *const c_void;
                out.nsegs = (o[1] & 0xFFFF_FFFF) as i32;
                out.nchain = (o[1] >> 32) as i32;
                out.chain = o[2] as usize as *const u32;
                out.version = (o[3] & 0xFFFF_FFFF) as u32;
                out.hwm = (o[3] >> 32) as u32;
                out.next_gen = o[4];
                0
            }
            Q_RESOWNER_LEAVE => {
                CurrentResourceOwner = p0.cast_mut();
                0
            }
            Q_RESOWNER_RELEASE => {
                if !p0.is_null() {
                    let o = p0.cast_mut();
                    ResourceOwnerRelease(o, 0, true, true);
                    ResourceOwnerRelease(o, 1, true, true);
                    ResourceOwnerRelease(o, 2, true, true);
                    ResourceOwnerDelete(o);
                }
                0
            }
            Q_BUFFILE_CLOSE_QUIET => {
                if !p0.is_null() {
                    BufFileClose(p0.cast_mut());
                }
                0
            }
            Q_META_MEMO_SLOT => sift_crt_leaf_query(47, ptr::null(), ptr::null(), 0),
            Q_META_BASE_SIZE => sift_crt_leaf_query(47, ptr::null(), ptr::null(), 1),
            Q_META_MOD_VER => sift_crt_leaf_query(47, ptr::null(), ptr::null(), 2),
            Q_META_NEW_FMT_J => u64::from(sift_new_format_journal),
            Q_META_TEST_F1 => {
                #[cfg(feature = "testing")]
                {
                    u64::from(super::pg_syms::sift_test_create_format1)
                }
                #[cfg(not(feature = "testing"))]
                {
                    0
                }
            }
            Q_META_FMT_VER => i64::from(sift_format_version) as u64,
            Q_META_FMT_CEIL => i64::from(sift_format_write_ceiling) as u64,
            Q_META_REL_INFO => {
                let mut o = [0u32; 5];
                sift_crt_leaf_query(54, p0, o.as_mut_ptr().cast(), 0);
                #[repr(C)]
                struct CMetaRelInfoOut {
                    oid: u32,
                    loc: CRelFileLocator,
                    rk: c_char,
                    pers: c_char,
                    has_storage: bool,
                }
                let out = &mut *p1.cast_mut().cast::<CMetaRelInfoOut>();
                out.oid = o[0];
                out.loc = CRelFileLocator {
                    spc_oid: o[1],
                    db_oid: o[2],
                    rel_number: o[3],
                };
                out.rk = (o[4] & 0xFF) as u8 as c_char;
                out.pers = ((o[4] >> 8) & 0xFF) as u8 as c_char;
                out.has_storage = ((o[4] >> 16) & 1) != 0;
                0
            }
            Q_META_OPS_PTRS => {
                let ptrs =
                    core::slice::from_raw_parts_mut(p0.cast_mut().cast::<*const c_void>(), 3);
                ptrs[0] = (&raw const sift_f2_inspect_ops).cast();
                ptrs[1] = (&raw const sift_f1_table_inspect_ops).cast();
                ptrs[2] = (&raw const sift_directory_inspect_ops).cast();
                0
            }
            Q_API_AM_IS_DER => {
                if i0 == -1 {
                    let kind = *(p0.cast::<u8>().add(8).cast::<c_int>());
                    u64::from(kind == 9)
                } else if i0 == -2 {
                    let am = super::leaf_q_ext::dispatch_q_part2(
                        super::Q_SQL_REL_AM,
                        p0,
                        ptr::null(),
                        0,
                    ) as u32;
                    u64::from(super::pg_syms::sift_am_oid_is_derived(am))
                } else {
                    u64::from(matches!(i0, 3 | 4 | 5))
                }
            }
            Q_TBL_IS_TABLE => u64::from(sift_tbl_is_table(p0.cast_mut())),
            Q_COL_IS_INDEX => u64::from(sift_col_is_index(p0.cast_mut())),
            Q_PLAN_CACHE_PEEK => u64::from(
                crate::f2d_storage_ffi::f2_meta_plan_ffi::sift_col_meta_plan_cache_peek(
                    p0.cast(),
                    p1.cast_mut().cast(),
                ),
            ),
            Q_STRUCT_READ_ACTIVE => u64::from(sift_struct_read_active()),
            Q_WT_IS_BULK => {
                let wt = &*p0.cast::<super::pg_syms::CSiftWriteTarget>();
                u64::from(!wt.bulk.is_null())
            }
            Q_WT_EXPECT => (*p0.cast::<super::pg_syms::CSiftWriteTarget>()).expect,
            Q_WT_INDEX => (*p0.cast::<super::pg_syms::CSiftWriteTarget>()).index as usize as u64,
            Q_WT_SPARE_TAKE => {
                let wt = &mut *p0.cast_mut().cast::<super::pg_syms::CSiftWriteTarget>();
                #[repr(C)]
                struct CWtTake {
                    want: u32,
                    min: u32,
                    start: u32,
                    got: u32,
                }
                let args = &mut *p1.cast_mut().cast::<CWtTake>();
                for i in (0..wt.nspare).rev() {
                    let e = &mut *wt.spare.add(i as usize);
                    if e.nblocks >= args.min {
                        let take = e.nblocks.min(args.want);
                        args.start = e.start;
                        args.got = take;
                        e.start += take;
                        e.nblocks -= take;
                        if e.nblocks == 0 {
                            *e = *wt.spare.add((wt.nspare - 1) as usize);
                            wt.nspare -= 1;
                        }
                        return 1;
                    }
                }
                0
            }
            Q_WT_BULK_TAKE => {
                let wt = &mut *p0.cast_mut().cast::<super::pg_syms::CSiftWriteTarget>();
                let start = wt.next;
                wt.next = wt.next.wrapping_add(i0 as u32);
                *p1.cast_mut().cast::<u32>() = start;
                0
            }
            Q_PAGE_INIT_DATA => {
                sift_page_init_data(p0.cast_mut(), i0 as u16, *p1.cast::<u64>());
                0
            }
            Q_PAGE_SET_USED => {
                sift_page_set_used(p0.cast_mut(), i0 as u16);
                0
            }
            Q_PAGE_DATA_PTR => {
                // `SiftPageGetData(page)` = `page + MAXALIGN(SizeOfPageHeaderData)` = `page + 24`.
                p0.cast::<u8>().add(24) as usize as u64
            }
            Q_WT_BM25_F21 => {
                if p0.is_null() {
                    return 0;
                }
                let wt = &*p0.cast::<super::pg_syms::CSiftWriteTarget>();
                if wt.have_meta {
                    let flags = *wt.meta.as_ptr().add(20).cast::<u32>();
                    return u64::from((flags & 2048) != 0);
                }
                if wt.index.is_null() {
                    return 0;
                }
                let (mut h, mut fl) = (0u32, 0u32);
                u64::from(
                    crate::r3_f1_ct_ffi::f1_store_entry_ffi::sift_store_meta_peek(
                        wt.index, &mut h, &mut fl,
                    ) && (fl & 2048) != 0,
                )
            }
            Q_WT_SET_BULK_PAGES => {
                let wt = &mut *p0.cast_mut().cast::<super::pg_syms::CSiftWriteTarget>();
                let bytes = i0 as usize;
                let pages = (bytes / 8192).clamp(1, 64) as u16;
                wt.bulk_pages = pages;
                0
            }
            Q_WT_SET_EXPECT => {
                let wt = &mut *p0.cast_mut().cast::<super::pg_syms::CSiftWriteTarget>();
                wt.expect = (i0 as u64).div_ceil(8160);
                0
            }
            Q_WT_PACE_WORKER => {
                let wt = &mut *p0.cast_mut().cast::<super::pg_syms::CSiftWriteTarget>();
                wt.paced = i0 != 0;
                0
            }
            Q_WT_CHARGE => {
                let wt = &*p0.cast::<super::pg_syms::CSiftWriteTarget>();
                if wt.paced {
                    sift_f2_pace_pages(i0 as usize);
                }
                0
            }
            Q_WT_META_STATE => {
                if p0.is_null() {
                    if i0 == 11 {
                        #[cfg(feature = "testing")]
                        {
                            let sf = super::pg_syms::sift_test_segfmt;
                            return u64::from(sf == 0 || sf >= 10);
                        }
                        #[cfg(not(feature = "testing"))]
                        {
                            return 1;
                        }
                    }
                    #[cfg(feature = "testing")]
                    {
                        return match i0 {
                            0 => super::pg_syms::sift_test_sr_demand,
                            1 => super::pg_syms::sift_test_sr_ahead,
                            10 => {
                                super::pg_syms::sift_test_sr_demand =
                                    super::pg_syms::sift_test_sr_demand.wrapping_add(1);
                                0
                            }
                            _ => 0,
                        };
                    }
                    #[cfg(not(feature = "testing"))]
                    {
                        return 0;
                    }
                }
                if i0 == 10 {
                    // Read `SiftPageOpaqueData` from page buffer `p0` at offset 8176.
                    let b = p0.cast::<u8>();
                    let ty = *b.add(8176).cast::<u16>();
                    if !p1.is_null() {
                        *p1.cast_mut().cast::<u64>() = *b.add(8184).cast::<u64>();
                    }
                    return (1u64 << 16) | u64::from(ty);
                }
                let wt = &mut *p0.cast_mut().cast::<super::pg_syms::CSiftWriteTarget>();
                match i0 {
                    0 => i64::from(wt.mode) as u64,
                    1 => {
                        let out =
                            core::slice::from_raw_parts_mut(p1.cast_mut().cast::<*mut c_void>(), 2);
                        out[0] = wt.spare.cast();
                        out[1] = wt.taken.cast();
                        ((wt.ntaken as u32 as u64) << 32) | (wt.nspare as u32 as u64)
                    }
                    2 => {
                        wt.nspare = 0;
                        0
                    }
                    3 => {
                        let out = core::slice::from_raw_parts_mut(p1.cast_mut().cast::<u64>(), 3);
                        out[0] = wt.spare as usize as u64;
                        out[1] = wt.nspare as u32 as u64;
                        out[2] = u64::from(wt.next);
                        0
                    }
                    4 => {
                        let inp = core::slice::from_raw_parts(p1.cast::<u64>(), 3);
                        wt.nspare = inp[1] as c_int;
                        wt.next = inp[2] as u32;
                        0
                    }
                    v if v >= 20 => {
                        wt.taken = p1.cast_mut().cast();
                        wt.ntaken = (v - 20) as c_int;
                        wt.maxtaken = wt.ntaken;
                        wt.nspare = 0;
                        0
                    }
                    _ => 0,
                }
            }
            Q_TEST_MAX_EXTENTS => {
                const SIFT_MAX_EXTENTS: u64 = 1002;
                #[cfg(feature = "testing")]
                {
                    let v = super::pg_syms::sift_test_max_extents;
                    if v > 0 { v as u64 } else { SIFT_MAX_EXTENTS }
                }
                #[cfg(not(feature = "testing"))]
                {
                    SIFT_MAX_EXTENTS
                }
            }
            Q_SR_SH_BLKS_READ => pgBufferUsage.shared_blks_read as u64,
            Q_SR_IO_COMBINE => io_combine_limit.max(1) as u64,
            Q_SR_EFF_IO_CONC => i64::from(effective_io_concurrency) as u64,
            Q_SR_TEST_AHEAD_COLD => {
                #[cfg(feature = "testing")]
                {
                    u64::from(super::pg_syms::sift_test_ahead_cold)
                }
                #[cfg(not(feature = "testing"))]
                {
                    0
                }
            }
            Q_SR_PREFETCH_LIM => {
                let wm = work_mem.max(64) as usize * 1024;
                (wm / 8192).clamp(16, 4096) as u64
            }
            Q_SR_UNLOCK_BUF => {
                LockBuffer(i0 as c_int, BUFFER_LOCK_UNLOCK);
                0
            }
            Q_SR_RELEASE_BUF => {
                ReleaseBuffer(i0 as c_int);
                0
            }
            Q_SR_STREAM_END => {
                let sr = &mut *p0.cast_mut().cast::<super::pg_syms::CSiftStreamReader>();
                if !sr.stream.is_null() {
                    read_stream_end(sr.stream);
                    sr.stream = ptr::null_mut();
                }
                0
            }

            _ => super::leaf_q_rt::dispatch_q_part1_rt(op, p0, p1, i0),
        }
    }
}
