//! Part 1 throwing leaf op dispatcher (Worker / Parbuild / Subsystem Init, OP 144..199).

//! runtime, IO, writer, stream-reader, parbuild, and init orchestration in Rust.

use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::cb_sql::{
    PREV_GUARD_START, PREV_OA_HOOK, PREV_PER_NODE, PREV_PER_PLAN, index_retire_begin,
    r3_cache_assign_cb, r3_cache_reclaim_cb, r3_cache_xact_cb, r3_entry_finish, r3_entry_rel_info,
    r3_entry_start, r3_forget_del_files, r3_forget_sub_files, r3_guard_exec_start,
    r3_index_retire_xact, r3_object_access, r3_per_node, r3_per_plan, r3_sr_stream_cb,
    r3_subxact_entry, r3_xact_entry,
};
use super::pg_syms::{
    ACCESS_EXCLUSIVE_LOCK, ACCESS_SHARE_LOCK, BUFFER_LOCK_UNLOCK, CErrorDataHead, CParCommonHead,
    CSiftCheck, CSiftExtent, CSiftOwnerSql, CSiftParLeader, CSiftParWorker, CSiftStreamReader,
    CSiftWriteTarget, DefineCustomBoolVariable, DefineCustomIntVariable,
    DefineCustomStringVariable, ExecutorFinish_hook, ExecutorRun_hook, ExecutorStart_hook,
    FreeErrorData, GUC_DISALLOW_IN_AUTO_FILE, GUC_DISALLOW_IN_FILE, GUC_NO_RESET, GUC_NO_RESET_ALL,
    GUC_NO_SHOW_ALL, GUC_NOT_IN_SAMPLE, GUC_UNIT_KB, GUC_UNIT_MS, GetExplainExtensionId,
    INT8ARRAYOID, INVALID_BUFFER, IsTransactionState, LWLockInitialize, LWLockNewTrancheId,
    LWLockRegisterTranche, LockBuffer, MAX_KILOBYTES, MemoryContextDelete, PGC_S_OVERRIDE,
    PGC_SIGHUP, PGC_SUSET, PGC_USERSET, ProcessUtility_hook, RELATION_RELATION_ID,
    ROW_EXCLUSIVE_LOCK, RegisterExtensionExplainOption, RegisterSubXactCallback,
    RegisterXactCallback, ReleaseBuffer, SHARE_LOCK, SHARE_UPDATE_EXCLUSIVE_LOCK, SIFT_CHECK_WHOLE,
    SIFT_MAINT_MAX_WORKERS, SPI_OK_SELECT, SetConfigOption, UnlockReleaseBuffer,
    create_upper_paths_hook, explain_per_node_hook, explain_per_plan_hook, get_relation_info_hook,
    index_close, object_access_hook, on_proc_exit, pfree, planner_hook, read_stream_end,
    set_join_pathlist_hook, set_rel_pathlist_hook, sift_backend_cache_kb, sift_catalog,
    sift_col_track_init, sift_library_build, sift_log_min_duration, sift_maint_assign_max_workers,
    sift_maint_aux_workers, sift_maint_ring, sift_max_maint_workers_val,
    sift_max_server_memory_usage, sift_page_init_data, sift_page_set_used, sift_r3_before_hooks,
    sift_r3_explain_ext_id, sift_r3_session_build_val, sift_r3_sift_hooks, sift_shared_cache_kb,
    table_close,
};
use super::{
    ERRCODE_NULL_NOT_ALLOWED, OP_BMS_ADD, OP_BUFFILE_CREATE, OP_BUFFILE_SEEK, OP_CACHE_EVICT_ALL,
    OP_CACHE_EVICT_ONE, OP_CACHE_OLDEST, OP_CAT_PRIME, OP_CHECK_DIRECT, OP_CHECK_DISPATCH_REL,
    OP_CHECK_ONE_EXEC, OP_CHECK_PUT_PROB, OP_CHECK_RETHROW, OP_CHECK_SUBXACT, OP_COL_F1_TRACK_STEP,
    OP_COL_NOTE_FAILURE, OP_COLL_PROBE, OP_DATUM_CSTR_TEXT, OP_DATUM_HEAP_FORM, OP_DATUM_NUM_U64,
    OP_DATUM_NUMERIC_IN, OP_DATUM_NUMERIC_SUB, OP_DATUM_RESULT_ROW, OP_DATUM_TEXT_ARR_CSV,
    OP_DEFAULT_BTREE_OC, OP_DEPEND_BEGIN, OP_DEPEND_END, OP_DEPEND_NEXT, OP_DER_REQUEST,
    OP_DER_RESTART_SUBXACT, OP_DER_WANTS_RESTART, OP_EXPLAIN_CLOSE_GRP, OP_EXPLAIN_INDEX_STATS,
    OP_EXPLAIN_OPEN_GRP, OP_EXPLAIN_PROP_FLOAT, OP_EXPLAIN_PROP_INT, OP_EXPLAIN_PROP_TEXT,
    OP_EXPLAIN_PROP_UINT, OP_EXTEND_BY_BATCH, OP_EXTEND_ZEROED_BAS, OP_F2_MAINT_STEP,
    OP_F2_QUAR_INFO, OP_F2_RESCAN_REL, OP_FSM_REUSE_LOG, OP_FSM_REUSE_REDO, OP_HORIZON_COMPUTE,
    OP_HORIZON_REM, OP_INIT_SUBSYS, OP_LIM_DEFAULTS_ARR, OP_LOCK_REL_EXT, OP_LOG_PAGES,
    OP_LWLOCK_ACQ_MODE, OP_MAINT_REQ_WORKER, OP_MC_SUBMIT, OP_MCXT_ALLOC, OP_MCXT_ALLOC_ALIGNED,
    OP_MCXT_ALLOC_OWNER, OP_MCXT_ALLOC_ZERO, OP_MCXT_CREATE_ALLOCSET, OP_MCXT_CREATE_CACHE_IN,
    OP_MCXT_CREATE_CACHE_ROOT, OP_MCXT_CREATE_GEN, OP_MCXT_CREATE_SLAB, OP_MCXT_REPALLOC_HUGE,
    OP_META_PEEK_BLK0, OP_OPS_FORGET_DEL, OP_OPS_INDEX_RETIRE, OP_OPS_OBJ_ACCESS, OP_OWNER_SQL,
    OP_PALLOC, OP_PALLOC0, OP_PAR_BARRIER_AW, OP_PAR_CV_SLEEP, OP_PAR_END, OP_PAR_ENTER,
    OP_PAR_LAUNCH_CORE, OP_PAR_LAUNCH_WRK, OP_PAR_SETUP, OP_PAR_WAIT, OP_PAR_WAIT_FIN,
    OP_PAR_WRK_BEGIN, OP_PAR_WRK_END, OP_PART_APPENDS, OP_PART_LOCK_ACQ, OP_PART_STRIPES,
    OP_PROG_GATE_BUILD, OP_PROG_GATE_MAINT, OP_PROG_NOTICE, OP_PROG_PHASE_INPUTS,
    OP_PROG_PHASE_TOTAL, OP_PROG_RES_BOUND, OP_PROG_ROW_VIS_SYS, OP_PROG_TEST_OPEN, OP_PSTRDUP,
    OP_QUOTE_IDENT, OP_READS_CALL_MET, OP_READS_META_UPD, OP_REL_NBLOCKS, OP_REPALLOC,
    OP_RESCAN_BEGIN_SCAN, OP_RESCAN_END_TX, OP_RESCAN_SUBXACT_ONE, OP_RESOWNER_ENTER,
    OP_SCOPE_REFRESH_OWNER, OP_SR_COPY_STREAM, OP_SR_INIT_ENV, OP_SR_LOCK_CHECK, OP_SR_MULTI_WAVE,
    OP_SR_READ_BUF, OP_SR_READ_RANGE, OP_SR_READ_RANGES, OP_SR_STREAM_BEGIN, OP_SR_STREAM_NEXT,
    OP_SRF_INIT, OP_SRUN_TEST_PHASE, OP_SUBXACT_WARN_FREE, OP_SW_ALLOC_LOCAL, OP_SW_CALL_EMIT,
    OP_SW_EXTLIST_ADD, OP_SW_SPOOL_WRITE, OP_TEST_DISK_FULL, OP_TUPLESTORE_PUT, OP_VAC_LOCK_SHARE,
    OP_VERIFY_CALL_VISIT, OP_VERIFY_DIR_READ, OP_VERIFY_FREELIST, OP_VERIFY_GATE19, OP_VERIFY_HWM,
    OP_VERIFY_READ_VIEW, OP_VERIFY_SEG_EXT, OP_VERIFY_STORE_REM, OP_VERIFY_WBUF_LANES,
    OP_VERIFY_WBUF_NEXT, OP_WAIT_LATCH, OP_WAL_CONFLICT, OP_WRK_REG_BGW, OP_WRK_STAMP_OK,
    OP_WRK_SUBJECT, OP_WRK_SUBJECT_DB, OP_WT_BEGIN, OP_WT_FINISH_BULK, OP_WT_FINISH_LAYOUT,
    OP_WT_GET_PAGE, OP_WT_INIT_META_EX, OP_WT_LOG_BATCH, OP_WT_PUBLISH, OP_WT_PUT_BULK,
    OP_WT_PUT_PAGE, OP_WT_RESERVE_BELOW, OP_WT_SHARED_TAKE, OP_WT_SPARE_PUSH,
    OP_WT_STORE_UPDATE_REL, SiftCrtLeafArgs, leaf_sub, leaf_sub_shift, set_pg_err,
    sift_crt_leaf_op, sift_crt_leaf_query,
};
use crate::r3_core_ffi::dispatch::{sift_subxact_callback, sift_xact_callback};
use crate::r3_core_ffi::reader::CSrRange;
use crate::r3_core_ffi::st_try;
use crate::r3_csys_ffi::shm_dsmreg::sift_rs_dsm_try;
use crate::r3_f1_ct_ffi::ks_rel::sift_keystore_init;

use sift_abi::format::SIFT_PAGE_PAYLOAD;
#[inline]
unsafe fn leaf(op: u32, a: &mut SiftCrtLeafArgs, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_crt_leaf_op(op, a, err) }
}
trait CastPtrExt {
    fn cast_ptr<T>(self) -> *mut T;
}
impl CastPtrExt for u64 {
    #[inline]
    fn cast_ptr<T>(self) -> *mut T {
        self as usize as *mut T
    }
}

const SIFT_PAR_KEY_SHARED: u64 = 1;
const SIFT_PAR_KEY_PARTS: u64 = 2;
const SIFT_PAR_KEY_SNAPSHOT: u64 = 3;
const SIFT_PAR_KEY_WALUSAGE: u64 = 4;
const SIFT_PAR_KEY_BUFFERUSAGE: u64 = 5;
const SIFT_PAR_KEY_PROGRESS: u64 = 6;

#[repr(C)]
struct CR3ParLeader {
    pub_ldr: CSiftParLeader,
    pushed_active: bool,
}

pub(crate) unsafe fn dispatch_op_par(
    op: u32,
    a: &mut SiftCrtLeafArgs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates worker/parbuild/init leaf ops under `SIFT_HOST_TRY`.
    unsafe {
        match op {
            // ---- Worker & Parbuild ----
            OP_WRK_REG_BGW => {
                #[repr(C)]
                struct CExtra {
                    db: u32,
                    kind: c_int,
                    slot: c_int,
                    claim: u64,
                }
                let ex = CExtra {
                    db: super::pg_syms::MyDatabaseId,
                    kind: a.i[0] as c_int,
                    slot: a.i[1] as c_int,
                    claim: a.u[1],
                };
                let mut wa = SiftCrtLeafArgs::default();
                wa.p[0] = a.p[0];
                wa.p[1] = a.p[1];
                wa.p[2] = (&raw const ex).cast_mut().cast();
                wa.u[0] = a.u[0];
                wa.u[1] = core::mem::size_of::<CExtra>() as u64;
                st_try!(leaf(144, &mut wa, err));
                a.ret = wa.ret;
                SiftStatus::Ok
            }
            OP_WRK_STAMP_OK => SiftStatus::Ok,
            OP_WRK_SUBJECT => {
                a.i[0] = 1; // quote_qualified_identifier
                leaf(21, a, err)
            }
            OP_WRK_SUBJECT_DB => {
                let db = super::pg_syms::get_database_name(super::pg_syms::MyDatabaseId);
                if db.is_null() {
                    let mut pa = SiftCrtLeafArgs::default();
                    pa.i[0] = 5;
                    pa.p[0] = c"db".as_ptr().cast_mut().cast();
                    st_try!(leaf(4, &mut pa, err));
                    a.ret = pa.ret;
                } else {
                    a.ret = db as usize as u64;
                }
                SiftStatus::Ok
            }
            OP_PAR_ENTER => {
                let concurrent = a.u[0] != 0;
                let mut pa = SiftCrtLeafArgs::default();
                pa.i[0] = 1; // palloc0
                pa.u[0] = core::mem::size_of::<CR3ParLeader>() as u64;
                st_try!(leaf(4, &mut pa, err));
                let rl = &mut *pa.ret.cast_ptr::<CR3ParLeader>();
                let mut sa = SiftCrtLeafArgs::default();
                sa.i[0] = 7;
                sa.i[1] = 2; // if (!ActiveSnapshotSet()) PushActiveSnapshot(...)
                st_try!(leaf(248, &mut sa, err));
                rl.pushed_active = sa.ret != 0;
                let mut sn = SiftCrtLeafArgs::default();
                sn.i[0] = 7;
                sn.i[1] = 8; // concurrent ? RegisterSnapshot(GetTransactionSnapshot()) : SnapshotAny
                sn.u[0] = u64::from(concurrent);
                st_try!(leaf(248, &mut sn, err));
                rl.pub_ldr.snapshot = sn.ret as usize as *mut c_void;
                let mut ea = SiftCrtLeafArgs::default();
                ea.i[0] = 7;
                ea.i[1] = 0; // EnterParallelMode
                st_try!(leaf(248, &mut ea, err));
                a.ret = (&raw mut rl.pub_ldr) as usize as u64;
                SiftStatus::Ok
            }
            OP_PAR_SETUP => {
                let ldr = &mut *a.p[0].cast::<CSiftParLeader>();
                let worker = a.p[1];
                let snapshot = a.p[2];
                let shared_sz = a.u[0] as usize;
                let parts_sz = a.u[1] as usize;
                let nworkers = a.i[0] as c_int;
                let mut ca = SiftCrtLeafArgs::default();
                ca.i[0] = 0; // CreateParallelContext
                ca.p[0] = worker;
                ca.i[1] = i64::from(nworkers);
                st_try!(leaf(248, &mut ca, err));
                ldr.pcxt = ca.ret as usize as *mut c_void;
                let mut snap_sz = 0usize;
                if !snapshot.is_null() {
                    let mut es = SiftCrtLeafArgs::default();
                    es.i[0] = 7;
                    es.i[1] = 6; // EstimateSnapshotSpace
                    es.p[0] = snapshot;
                    st_try!(leaf(248, &mut es, err));
                    snap_sz = es.ret as usize;
                }
                let prog = crate::r3_core_ffi::progress_ops::sift_progress_plan(nworkers);
                let mut szs = [0usize; 6];
                let mut nchunks = 0usize;
                let mut nkeys = 0u64;
                if prog.slot >= 0 {
                    szs[nchunks] =
                        core::mem::size_of::<crate::r3_core_ffi::progress::CProgressHandle>();
                    nchunks += 1;
                    nkeys += 1;
                }
                szs[nchunks] = shared_sz;
                nchunks += 1;
                nkeys += 1;
                szs[nchunks] = parts_sz;
                nchunks += 1;
                nkeys += 1;
                if snap_sz > 0 {
                    szs[nchunks] = snap_sz;
                    nchunks += 1;
                    nkeys += 1;
                }
                szs[nchunks] = (nworkers as usize) * 32; // WalUsage
                nchunks += 1;
                nkeys += 1;
                szs[nchunks] = (nworkers as usize) * 128; // BufferUsage
                nchunks += 1;
                nkeys += 1;
                let mut da = SiftCrtLeafArgs::default();
                da.i[0] = 1; // InitializeParallelDSM
                da.p[0] = ldr.pcxt;
                da.p[1] = szs.as_mut_ptr().cast();
                da.i[1] = nchunks as i64;
                da.u[0] = nkeys;
                st_try!(leaf(248, &mut da, err));
                if da.ret == 0 {
                    crate::r3_core_ffi::progress_ops::sift_progress_launched(0);
                    let _ = dispatch_op_par(OP_PAR_END, a, err);
                    a.ret = 0;
                    return SiftStatus::Ok;
                }
                let alloc_ins = |key: u64, bytes: usize| -> Result<*mut c_void, SiftStatus> {
                    let mut ia = SiftCrtLeafArgs::default();
                    ia.i[0] = 2;
                    ia.p[0] = ldr.pcxt;
                    ia.u[0] = key;
                    ia.u[1] = bytes as u64;
                    let st = leaf(248, &mut ia, err);
                    if st != SiftStatus::Ok {
                        Err(st)
                    } else {
                        Ok(ia.ret as usize as *mut c_void)
                    }
                };
                if prog.slot >= 0 {
                    let kp = match alloc_ins(
                        SIFT_PAR_KEY_PROGRESS,
                        core::mem::size_of::<crate::r3_core_ffi::progress::CProgressHandle>(),
                    ) {
                        Ok(p) => p,
                        Err(st) => return st,
                    };
                    *kp.cast::<crate::r3_core_ffi::progress::CProgressHandle>() = prog;
                }
                ldr.shared = match alloc_ins(SIFT_PAR_KEY_SHARED, shared_sz) {
                    Ok(p) => p,
                    Err(st) => return st,
                };
                ldr.parts = match alloc_ins(SIFT_PAR_KEY_PARTS, parts_sz) {
                    Ok(p) => p,
                    Err(st) => return st,
                };
                if snap_sz > 0 {
                    let sp = match alloc_ins(SIFT_PAR_KEY_SNAPSHOT, snap_sz) {
                        Ok(p) => p,
                        Err(st) => return st,
                    };
                    let mut ss = SiftCrtLeafArgs::default();
                    ss.i[0] = 7;
                    ss.i[1] = 7; // SerializeSnapshot
                    ss.p[0] = snapshot;
                    ss.p[1] = sp;
                    st_try!(leaf(248, &mut ss, err));
                }
                ldr.walusage = match alloc_ins(SIFT_PAR_KEY_WALUSAGE, (nworkers as usize) * 32) {
                    Ok(p) => p,
                    Err(st) => return st,
                };
                ldr.bufferusage =
                    match alloc_ins(SIFT_PAR_KEY_BUFFERUSAGE, (nworkers as usize) * 128) {
                        Ok(p) => p,
                        Err(st) => return st,
                    };
                a.ret = 1;
                SiftStatus::Ok
            }
            OP_PAR_LAUNCH_WRK => {
                let ldr = &mut *a.p[0].cast::<CSiftParLeader>();
                let common = &mut *ldr.shared.cast::<CParCommonHead>();
                ldr.paced = super::pg_syms::sift_f2_pace_capture(common.pace.as_mut_ptr().cast());
                let mut la = SiftCrtLeafArgs::default();
                la.i[0] = 4; // LaunchParallelWorkers
                la.p[0] = ldr.pcxt;
                st_try!(leaf(248, &mut la, err));
                let n = la.ret as c_int;
                crate::r3_core_ffi::progress_ops::sift_progress_launched(n);
                #[cfg(feature = "testing")]
                {
                    super::pg_syms::sift_test_par_workers = n;
                }
                ldr.aux_workers = n;
                sift_maint_aux_workers(n);
                a.ret = n as u64;
                SiftStatus::Ok
            }
            OP_PAR_LAUNCH_CORE => {
                st_try!(dispatch_op_par(OP_PAR_LAUNCH_WRK, a, err));
                if a.ret == 0 {
                    return SiftStatus::Ok;
                }
                let ldr = &*a.p[0].cast::<CSiftParLeader>();
                let mut la = SiftCrtLeafArgs::default();
                la.i[0] = 5; // WaitForParallelWorkersToAttach
                la.p[0] = ldr.pcxt;
                st_try!(leaf(248, &mut la, err));
                a.ret = 1;
                SiftStatus::Ok
            }
            OP_PAR_WAIT => {
                let ldr = &mut *a.p[0].cast::<CSiftParLeader>();
                if !ldr.pcxt.is_null() {
                    let mut wa = SiftCrtLeafArgs::default();
                    wa.p[0] = ldr.pcxt;
                    st_try!(leaf_sub(125, 6, &mut wa, err));
                    sift_maint_aux_workers(-ldr.aux_workers);
                    ldr.aux_workers = 0;
                    crate::r3_core_ffi::progress_ops::sift_progress_pause();
                    let nw = *ldr.pcxt.cast::<u8>().add(28).cast::<c_int>() as usize;
                    let mut worker_wal = 0u64;
                    for i in 0..nw {
                        let mut ac = SiftCrtLeafArgs::default();
                        ac.i[1] = 2; // InstrAccumParallelQuery
                        ac.p[0] = ldr.bufferusage.cast::<u8>().add(i * 128).cast();
                        ac.p[1] = ldr.walusage.cast::<u8>().add(i * 32).cast();
                        let st = leaf_sub(248, 8, &mut ac, err);
                        if st != SiftStatus::Ok {
                            crate::r3_core_ffi::progress_ops::sift_progress_resume();
                            return st;
                        }
                        worker_wal = worker_wal.wrapping_add(ac.ret);
                    }
                    if ldr.paced && worker_wal > 0 {
                        super::pg_syms::sift_f2_pace_advance_wal(worker_wal);
                    }
                    crate::r3_core_ffi::progress_ops::sift_progress_resume();
                }
                SiftStatus::Ok
            }
            OP_PAR_END => {
                let rl = &mut *a.p[0].cast::<CR3ParLeader>();
                let s = rl.pub_ldr.snapshot;
                let pushed = rl.pushed_active;
                rl.pushed_active = false;
                let _ = super::pg_syms::ConditionVariableCancelSleep();
                if rl.pub_ldr.aux_workers > 0 {
                    sift_maint_aux_workers(-rl.pub_ldr.aux_workers);
                    rl.pub_ldr.aux_workers = 0;
                }
                if !rl.pub_ldr.pcxt.is_null() {
                    let mut da = SiftCrtLeafArgs::default();
                    da.i[0] = 6; // DestroyParallelContext
                    da.p[0] = rl.pub_ldr.pcxt;
                    let _ = leaf(248, &mut da, err);
                    rl.pub_ldr.pcxt = ptr::null_mut();
                }
                let mut ea = SiftCrtLeafArgs::default();
                ea.i[0] = 7;
                ea.i[1] = 1; // ExitParallelMode
                let _ = leaf(248, &mut ea, err);
                if !s.is_null() {
                    let mut us = SiftCrtLeafArgs::default();
                    us.i[0] = 7;
                    us.i[1] = 9; // if (IsMVCCSnapshot(s)) UnregisterSnapshot(s)
                    us.p[0] = s;
                    let _ = leaf(248, &mut us, err);
                }
                if pushed {
                    let mut ps = SiftCrtLeafArgs::default();
                    ps.i[0] = 7;
                    ps.i[1] = 3; // PopActiveSnapshot
                    let _ = leaf(248, &mut ps, err);
                }
                SiftStatus::Ok
            }
            OP_PAR_WRK_BEGIN => {
                let w = &mut *a.p[0].cast::<CSiftParWorker>();
                let toc = a.p[1];
                ptr::write_bytes(w, 0, 1);
                w.toc = toc;
                let lk = |key: u64, noerr: bool| -> Result<*mut c_void, SiftStatus> {
                    let mut la = SiftCrtLeafArgs::default();
                    la.i[0] = 3;
                    la.p[0] = toc;
                    la.u[0] = key;
                    la.u[1] = u64::from(noerr);
                    let st = leaf(248, &mut la, err);
                    if st != SiftStatus::Ok {
                        Err(st)
                    } else {
                        Ok(la.ret as usize as *mut c_void)
                    }
                };
                let snap_raw = match lk(SIFT_PAR_KEY_SNAPSHOT, true) {
                    Ok(p) => p,
                    Err(st) => return st,
                };
                w.shared = match lk(SIFT_PAR_KEY_SHARED, false) {
                    Ok(p) => p,
                    Err(st) => return st,
                };
                w.parts = match lk(SIFT_PAR_KEY_PARTS, false) {
                    Ok(p) => p,
                    Err(st) => return st,
                };
                let c = &*w.shared.cast::<CParCommonHead>();
                w.heaplock = if c.heaplock != 0 {
                    c.heaplock
                } else if c.isconcurrent {
                    SHARE_UPDATE_EXCLUSIVE_LOCK
                } else {
                    SHARE_LOCK
                };
                w.indexlock = if c.indexlock != 0 {
                    c.indexlock
                } else if c.isconcurrent {
                    ROW_EXCLUSIVE_LOCK
                } else {
                    ACCESS_EXCLUSIVE_LOCK
                };
                if c.heaprelid == 0 {
                    w.heap = ptr::null_mut();
                    w.index = match super::leaf_open_rel(0, c.indexrelid, ACCESS_SHARE_LOCK, err) {
                        Ok(p) => p,
                        Err(st) => return st,
                    };
                    w.indexlock = ACCESS_SHARE_LOCK;
                    w.info = ptr::null_mut();
                } else if c.indexrelid == 0 {
                    w.heaplock = if c.heaplock != 0 {
                        c.heaplock
                    } else {
                        ROW_EXCLUSIVE_LOCK
                    };
                    w.heap = match super::leaf_open_rel(2, c.heaprelid, w.heaplock, err) {
                        Ok(p) => p,
                        Err(st) => return st,
                    };
                    w.index = ptr::null_mut();
                    w.info = ptr::null_mut();
                } else {
                    w.heap = match super::leaf_open_rel(2, c.heaprelid, w.heaplock, err) {
                        Ok(p) => p,
                        Err(st) => return st,
                    };
                    if c.heaprelid == c.indexrelid {
                        w.index = w.heap;
                        w.indexlock = 0;
                        w.info = ptr::null_mut();
                    } else {
                        w.index =
                            match super::leaf_op::open_index_lock(c.indexrelid, w.indexlock, err) {
                                Ok(p) => p,
                                Err(st) => return st,
                            };
                        let mut bi = SiftCrtLeafArgs::default();
                        bi.i[0] = 9; // BuildIndexInfo
                        bi.p[0] = w.index;
                        bi.u[0] = u64::from(c.isconcurrent);
                        st_try!(leaf(248, &mut bi, err));
                        w.info = bi.ret as usize as *mut c_void;
                    }
                }
                w.restored = !snap_raw.is_null();
                if !snap_raw.is_null() {
                    let mut rs = SiftCrtLeafArgs::default();
                    rs.i[0] = 7;
                    rs.i[1] = 4; // RegisterSnapshot(RestoreSnapshot)
                    rs.p[0] = snap_raw;
                    st_try!(leaf(248, &mut rs, err));
                    w.snapshot = rs.ret as usize as *mut c_void;
                } else {
                    let mut sn = SiftCrtLeafArgs::default();
                    sn.i[0] = 7;
                    sn.i[1] = 8; // SnapshotAny
                    sn.u[0] = 0;
                    st_try!(leaf(248, &mut sn, err));
                    w.snapshot = sn.ret as usize as *mut c_void;
                }
                let mut ia = SiftCrtLeafArgs::default();
                ia.i[0] = 8;
                ia.i[1] = 0; // InstrStartParallelQuery
                st_try!(leaf(248, &mut ia, err));
                super::pg_syms::sift_f2_pace_attach_parallel(c.pace.as_ptr().cast());
                if let Ok(kp) = lk(SIFT_PAR_KEY_PROGRESS, true)
                    && !kp.is_null()
                {
                    let h = *kp.cast::<crate::r3_core_ffi::progress::CProgressHandle>();
                    crate::r3_core_ffi::progress_ops::sift_progress_attach(
                        h,
                        super::pg_syms::ParallelWorkerNumber + 1,
                    );
                }
                SiftStatus::Ok
            }
            OP_PAR_WRK_END => {
                let w = &mut *a.p[0].cast::<CSiftParWorker>();
                super::pg_syms::sift_f2_pace_detach_parallel();
                crate::r3_core_ffi::progress_ops::sift_progress_detach();
                if !w.toc.is_null() {
                    let toc_lk = |key: u64| -> *mut c_void {
                        let mut la = SiftCrtLeafArgs::default();
                        la.p[0] = w.toc;
                        la.u[0] = key;
                        la.u[1] = 1;
                        let _ = leaf_sub(248, 3, &mut la, err);
                        la.ret as usize as *mut c_void
                    };
                    let (bu, wu) = (
                        toc_lk(SIFT_PAR_KEY_BUFFERUSAGE),
                        toc_lk(SIFT_PAR_KEY_WALUSAGE),
                    );
                    if !bu.is_null() && !wu.is_null() {
                        let mut ie = SiftCrtLeafArgs::default();
                        ie.i[1] = 1; // InstrEndParallelQuery
                        ie.p[0] = bu;
                        ie.p[1] = wu;
                        let _ = leaf_sub(248, 8, &mut ie, err);
                    }
                }
                if w.restored && !w.snapshot.is_null() {
                    let mut us = SiftCrtLeafArgs::default();
                    us.i[0] = 7;
                    us.i[1] = 5; // UnregisterSnapshot
                    us.p[0] = w.snapshot;
                    let _ = leaf(248, &mut us, err);
                    w.snapshot = ptr::null_mut();
                }
                if !w.index.is_null() && w.index != w.heap {
                    super::pg_syms::relation_close(w.index, w.indexlock);
                    w.index = ptr::null_mut();
                }
                if !w.heap.is_null() {
                    table_close(w.heap, w.heaplock);
                    w.heap = ptr::null_mut();
                }
                SiftStatus::Ok
            }
            OP_OPS_OBJ_ACCESS => {
                a.i[0] = 0; // pg_class_aclcheck_ext(ACL_MAINTAIN)
                leaf(161, a, err)
            }
            OP_OPS_INDEX_RETIRE | OP_OPS_FORGET_DEL => SiftStatus::Ok,

            // ---- Subsystem Init (`_PG_init` sub-initializers 0..9) ----
            OP_INIT_SUBSYS => init_subsys(a.i[0]),
            _ => SiftStatus::Ok,
        }
    }
}

unsafe extern "C" fn r3_plain_rel_inval(_arg: usize, _cacheid: i32, _hashvalue: u32) {
    crate::r3_core_ffi::dispatch::sift_dispatch_invalidate();
}

unsafe fn init_subsys(which: i64) -> SiftStatus {
    // SAFETY: registers PG GUCs, hooks, and callbacks during `_PG_init`.
    unsafe {
        match which {
            0 => {
                // `sift_cache_budget_define_gucs`
                sift_xact_callback(Some(r3_cache_xact_cb), ptr::null_mut());
                super::shm_budget_host::sift_shm_register_cache_reclaim(Some(r3_cache_reclaim_cb));
                let chk =
                    sift_crt_leaf_query(134, ptr::null(), ptr::null(), 4) as usize as *mut c_void;
                DefineCustomIntVariable(
                    c"sift.backend_cache_kb".as_ptr(),
                    c"Memory per backend that every cache of the extension keeps together for the next statement (0: no cache is kept).".as_ptr(),
                    c"The least recently used entry that no statement holds is dropped from whichever cache has it when another needs room; an entry that alone is larger than the total is not kept.".as_ptr(),
                    &raw mut sift_backend_cache_kb,
                    32 * 1024,
                    0,
                    MAX_KILOBYTES,
                    PGC_SUSET,
                    GUC_UNIT_KB,
                    chk,
                    r3_cache_assign_cb as *mut c_void,
                    ptr::null_mut(),
                );
            }
            1 => {
                // `sift_explain_init` (PG 18+)
                sift_r3_explain_ext_id = GetExplainExtensionId(c"pg_sift".as_ptr());
                let opt =
                    sift_crt_leaf_query(134, ptr::null(), ptr::null(), 11) as usize as *mut c_void;
                if !opt.is_null() {
                    RegisterExtensionExplainOption(c"sift".as_ptr(), opt);
                }
                PREV_PER_PLAN.with(|c| c.set(explain_per_plan_hook));
                explain_per_plan_hook = Some(r3_per_plan);
                PREV_PER_NODE.with(|c| c.set(explain_per_node_hook));
                explain_per_node_hook = Some(r3_per_node);
            }
            2 => {
                // `sift_build_guard_init`
                let chk =
                    sift_crt_leaf_query(134, ptr::null(), ptr::null(), 5) as usize as *mut c_void;
                DefineCustomStringVariable(
                    c"sift.session_build".as_ptr(),
                    c"The build of pg_sift this session loaded; its parallel workers must run the same one.".as_ptr(),
                    ptr::null(),
                    &raw mut sift_r3_session_build_val,
                    c"".as_ptr(),
                    PGC_SUSET,
                    GUC_NO_SHOW_ALL
                        | GUC_NOT_IN_SAMPLE
                        | GUC_NO_RESET
                        | GUC_NO_RESET_ALL
                        | GUC_DISALLOW_IN_FILE
                        | GUC_DISALLOW_IN_AUTO_FILE,
                    chk,
                    ptr::null_mut(),
                    ptr::null_mut(),
                );
                SetConfigOption(
                    c"sift.session_build".as_ptr(),
                    sift_library_build(),
                    PGC_SUSET,
                    PGC_S_OVERRIDE,
                );
                PREV_GUARD_START.with(|c| c.set(ExecutorStart_hook));
                ExecutorStart_hook = Some(r3_guard_exec_start);
            }
            3 => {
                // `sift_memcensus_init` (testing)
                #[cfg(feature = "testing")]
                {
                    DefineCustomIntVariable(
                        c"sift.test_mem_census_kb".as_ptr(),
                        c"Log a memory census line when kept memory grows by at least this many kB (-1: off).".as_ptr(),
                        ptr::null(),
                        &raw mut super::pg_syms::sift_r3_census_kb_val,
                        -1,
                        -1,
                        MAX_KILOBYTES,
                        PGC_USERSET,
                        GUC_NOT_IN_SAMPLE,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    );
                    super::pg_syms::sift_r3_census_prev_run = ExecutorRun_hook;
                    ExecutorRun_hook = sift_crt_leaf_query(134, ptr::null(), ptr::null(), 13)
                        as usize as *mut c_void;
                    super::pg_syms::sift_r3_census_prev_util = ProcessUtility_hook;
                    ProcessUtility_hook = sift_crt_leaf_query(134, ptr::null(), ptr::null(), 14)
                        as usize as *mut c_void;
                    on_proc_exit(super::cb_sql::r3_census_exit_cb, 0);
                }
            }
            4 => {
                // `sift_limits_init` (testing)
                #[cfg(feature = "testing")]
                {
                    let defs = sift_crt_leaf_query(340, ptr::null(), ptr::null(), 403) as usize
                        as *const i64;
                    let eff = sift_crt_leaf_query(340, ptr::null(), ptr::null(), 404) as usize
                        as *mut i64;
                    let count = sift_crt_leaf_query(340, ptr::null(), ptr::null(), 405) as usize;
                    if !defs.is_null() && !eff.is_null() {
                        ptr::copy_nonoverlapping(defs, eff, count);
                    }
                    let chk = sift_crt_leaf_query(200, ptr::null(), ptr::null(), 7) as usize
                        as *mut c_void;
                    DefineCustomStringVariable(
                        c"sift.test_limits".as_ptr(),
                        c"Comma-separated id=value overrides for SIFT_LIMITS.".as_ptr(),
                        ptr::null(),
                        &raw mut super::pg_syms::sift_r3_test_limits_val,
                        c"".as_ptr(),
                        PGC_USERSET,
                        GUC_NOT_IN_SAMPLE,
                        chk,
                        super::cb_sql::r3_limits_assign_cb as *mut c_void,
                        ptr::null_mut(),
                    );
                }
            }
            5 => {
                // `sift_worker_init`
                DefineCustomIntVariable(
                    c"sift.max_maint_workers".as_ptr(),
                    c"The most background workers of sift (promotion, merge, tracking, rollup, table and quarantine workers) that run at once in the server.".as_ptr(),
                    c"A request that finds that many running is refused with a LOG line at most once an hour for its job, and its work is left to the inserting sessions, VACUUM and the next request. The server's own max_worker_processes still bounds the sum.".as_ptr(),
                    &raw mut sift_max_maint_workers_val,
                    2,
                    0,
                    SIFT_MAINT_MAX_WORKERS,
                    PGC_SIGHUP,
                    0,
                    ptr::null_mut(),
                    sift_maint_assign_max_workers as *mut c_void,
                    ptr::null_mut(),
                );
            }
            6 => {
                // `sift_dispatch_begin`
                sift_r3_before_hooks.planner = planner_hook;
                sift_r3_before_hooks.rel_info = get_relation_info_hook;
                sift_r3_before_hooks.rel_paths = set_rel_pathlist_hook;
                sift_r3_before_hooks.join_paths = set_join_pathlist_hook;
                sift_r3_before_hooks.upper_paths = create_upper_paths_hook;
                sift_r3_before_hooks.start = ExecutorStart_hook;
                sift_r3_before_hooks.run = ExecutorRun_hook;
                sift_r3_before_hooks.finish = ExecutorFinish_hook;
                RegisterXactCallback(r3_xact_entry, ptr::null_mut());
                RegisterSubXactCallback(r3_subxact_entry, ptr::null_mut());
            }
            7 => {
                // `sift_dispatch_end`
                let take_ptr = |hook: *mut *mut c_void,
                                before: *mut c_void,
                                dst: *mut *mut c_void,
                                q_idx: i64| {
                    *dst = *hook;
                    if *hook != before {
                        *hook = sift_crt_leaf_query(134, ptr::null(), ptr::null(), q_idx) as usize
                            as *mut c_void;
                    }
                };
                #[cfg(feature = "testing")]
                let plan_q = 12i64;
                #[cfg(not(feature = "testing"))]
                let plan_q = 6i64;
                take_ptr(
                    &raw mut planner_hook,
                    sift_r3_before_hooks.planner,
                    &raw mut sift_r3_sift_hooks.planner,
                    plan_q,
                );
                sift_r3_sift_hooks.rel_info = get_relation_info_hook;
                if get_relation_info_hook != sift_r3_before_hooks.rel_info {
                    get_relation_info_hook = Some(r3_entry_rel_info);
                }
                take_ptr(
                    &raw mut set_rel_pathlist_hook,
                    sift_r3_before_hooks.rel_paths,
                    &raw mut sift_r3_sift_hooks.rel_paths,
                    7,
                );
                take_ptr(
                    &raw mut set_join_pathlist_hook,
                    sift_r3_before_hooks.join_paths,
                    &raw mut sift_r3_sift_hooks.join_paths,
                    8,
                );
                take_ptr(
                    &raw mut create_upper_paths_hook,
                    sift_r3_before_hooks.upper_paths,
                    &raw mut sift_r3_sift_hooks.upper_paths,
                    9,
                );
                sift_r3_sift_hooks.start = ExecutorStart_hook;
                if ExecutorStart_hook != sift_r3_before_hooks.start {
                    ExecutorStart_hook = Some(r3_entry_start);
                }
                take_ptr(
                    &raw mut ExecutorRun_hook,
                    sift_r3_before_hooks.run,
                    &raw mut sift_r3_sift_hooks.run,
                    10,
                );
                sift_r3_sift_hooks.finish = ExecutorFinish_hook;
                if ExecutorFinish_hook != sift_r3_before_hooks.finish {
                    ExecutorFinish_hook = Some(r3_entry_finish);
                }
                crate::r3_core_ffi::dispatch::sift_syscache_register(
                    57,
                    Some(r3_plain_rel_inval),
                    0,
                );
                crate::r3_core_ffi::dispatch::sift_syscache_register(
                    34,
                    Some(r3_plain_rel_inval),
                    0,
                );
            }
            8 => {
                // `sift_ops_init`
                DefineCustomIntVariable(
                    c"sift.log_min_duration".as_ptr(),
                    c"Logs the promotions, merges and maintenance worker runs of an index that take at least this long (ms), -1 to log none.".as_ptr(),
                    ptr::null(),
                    &raw mut sift_log_min_duration,
                    1000,
                    -1,
                    i32::MAX,
                    PGC_SUSET,
                    GUC_UNIT_MS,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                );
                PREV_OA_HOOK.with(|c| c.set(object_access_hook));
                object_access_hook = Some(r3_object_access);
                sift_xact_callback(Some(r3_index_retire_xact), ptr::null_mut());
                if IsTransactionState() {
                    index_retire_begin();
                }
                sift_xact_callback(Some(r3_forget_del_files), ptr::null_mut());
                sift_subxact_callback(Some(r3_forget_sub_files), ptr::null_mut());
                sift_col_track_init();
                sift_keystore_init();
            }
            9 => {
                // `sift_shm_budget_define_gucs`
                DefineCustomIntVariable(
                    c"sift.shared_cache_kb".as_ptr(),
                    c"Deprecated no-op (kept for configuration compatibility; pg_sift uses PostgreSQL shared_buffers and backend-local caches).".as_ptr(),
                    ptr::null(),
                    &raw mut sift_shared_cache_kb,
                    0,
                    0,
                    MAX_KILOBYTES,
                    PGC_SIGHUP,
                    GUC_UNIT_KB,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                );
                DefineCustomIntVariable(
                    c"sift.max_server_memory_usage".as_ptr(),
                    c"Cluster-wide memory admission cap across per-backend caches and operators (0: unbounded).".as_ptr(),
                    c"Triggers spill/backpressure above 80% and refuses new cache growth at 100% before OOM.".as_ptr(),
                    &raw mut sift_max_server_memory_usage,
                    0,
                    0,
                    MAX_KILOBYTES,
                    PGC_SUSET,
                    GUC_UNIT_KB,
                    ptr::null_mut(),
                    super::cb_sql::r3_shm_max_mem_assign_cb as *mut c_void,
                    ptr::null_mut(),
                );
                #[cfg(feature = "testing")]
                DefineCustomBoolVariable(
                    c"sift.enable_shared_cache".as_ptr(),
                    c"Testing no-op (shared cache tier removed).".as_ptr(),
                    ptr::null(),
                    &raw mut super::pg_syms::sift_enable_shared_cache_val,
                    false,
                    PGC_USERSET,
                    GUC_NOT_IN_SAMPLE,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                );
            }
            _ => {}
        }
    }
    SiftStatus::Ok
}
