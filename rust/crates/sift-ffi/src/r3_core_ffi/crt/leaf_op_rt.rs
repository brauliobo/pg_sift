//! Part 1 throwing leaf op dispatcher (Misc / Runtime / Horizon / Check, OP 110..143).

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

const SIFT_PART_LOCK_STRIPES: usize = 4096;
const SIFT_PART_APPEND_SLOTS: usize = 4096;
std::thread_local! {
    static PART_STRIPES_SHM: Cell<*mut c_void> = const { Cell::new(ptr::null_mut()) };
    static PART_APPENDS_SHM: Cell<*mut c_void> = const { Cell::new(ptr::null_mut()) };
}
unsafe extern "C" fn part_stripes_init(ptr: *mut c_void, _arg: *mut c_void) {
    unsafe {
        let base = (((ptr as usize) + 127) & !127) as *mut u8;
        let tranche = LWLockNewTrancheId();
        for i in 0..SIFT_PART_LOCK_STRIPES {
            super::leaf_q_ext::dispatch_q_part2(
                super::Q_SHM_COMB_QINIT,
                base.add(i * 128).cast(),
                ptr::null(),
                i64::from(tranche),
            );
        }
    }
}
unsafe extern "C" fn part_appends_init(ptr: *mut c_void, _arg: *mut c_void) {
    unsafe {
        let base = (((ptr as usize) + 127) & !127) as *mut u8;
        ptr::write_bytes(base, 0, SIFT_PART_APPEND_SLOTS * 128);
    }
}

pub(crate) unsafe fn dispatch_op_rt(
    op: u32,
    a: &mut SiftCrtLeafArgs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates runtime leaf ops under `SIFT_HOST_TRY`.
    unsafe {
        match op {
            // ---- Misc / Runtime / Horizon / Extlock / Check ----
            OP_WAIT_LATCH => leaf(110, a, err),
            OP_COLL_PROBE => leaf(111, a, err),
            OP_WAL_CONFLICT => leaf(113, a, err),
            OP_LOG_PAGES => leaf(114, a, err),
            OP_FSM_REUSE_LOG => leaf_sub(225, 0, a, err),
            OP_FSM_REUSE_REDO => leaf_sub(225, 1, a, err),
            OP_DEPEND_BEGIN => leaf_sub(117, 0, a, err),
            OP_DEPEND_NEXT => leaf_sub(117, 1, a, err),
            OP_DEPEND_END => leaf_sub(117, 2, a, err),
            OP_OWNER_SQL => leaf_sub(120, 0, a, err),
            OP_SCOPE_REFRESH_OWNER => {
                let fc = a.p[0];
                if sift_crt_leaf_query(340, fc, ptr::null(), 100) != 0 {
                    return set_pg_err(
                        err,
                        ERRCODE_NULL_NOT_ALLOWED,
                        "scope follow record must not be null",
                        None,
                        None,
                    );
                }
                let arg0 = sift_crt_leaf_query(340, fc, ptr::null(), 0);
                let mut ga = SiftCrtLeafArgs::default();
                ga.i[0] = 1;
                ga.u[0] = arg0;
                st_try!(leaf(120, &mut ga, err));
                let pairs_oid = if ga.u[1] != 0 { 0u32 } else { ga.ret as u32 };
                let mut ma = SiftCrtLeafArgs::default();
                ma.i[0] = 0; // sift_rel_must_exist
                ma.u[0] = u64::from(pairs_oid);
                st_try!(leaf(201, &mut ma, err));
                let verified_oid = ma.ret as u32;
                let t0 = sift_crt_leaf_query(340, fc, ptr::null(), 300) as u32;
                let types = [t0, INT8ARRAYOID, INT8ARRAYOID];
                let n1 = sift_crt_leaf_query(340, fc, ptr::null(), 101) != 0;
                let n2 = sift_crt_leaf_query(340, fc, ptr::null(), 102) != 0;
                let values = [
                    arg0 as usize,
                    if n1 {
                        0
                    } else {
                        sift_crt_leaf_query(340, fc, ptr::null(), 1) as usize
                    },
                    if n2 {
                        0
                    } else {
                        sift_crt_leaf_query(340, fc, ptr::null(), 2) as usize
                    },
                ];
                let nulls = [
                    b' ' as c_char,
                    if n1 { b'n' } else { b' ' } as c_char,
                    if n2 { b'n' } else { b' ' } as c_char,
                ];
                let q = CSiftOwnerSql {
                    sql: c"SELECT sift._scope_refresh_for($1, $2, $3)".as_ptr(),
                    nargs: 3,
                    types: types.as_ptr(),
                    values: values.as_ptr(),
                    nulls: nulls.as_ptr(),
                    read_only: false,
                    limit: 0,
                    expect: SPI_OK_SELECT,
                    rows: None,
                    out: ptr::null_mut(),
                };
                let prev = crate::r3_core_ffi::small_pg::sift_rs_r3_follow_set_refreshing(true);
                let mut oa = SiftCrtLeafArgs::default();
                oa.i[0] = 0;
                oa.p[0] = (&raw const q).cast_mut().cast();
                oa.u[0] = u64::from(verified_oid);
                let st = leaf(120, &mut oa, err);
                let _ = crate::r3_core_ffi::small_pg::sift_rs_r3_follow_set_refreshing(prev);
                st
            }
            OP_MC_SUBMIT => {
                // `a.p = [arena, queue, adapter, req]`, `a.u[0] = used`.
                // Calls `sift_comb_submit` directly in Rust (`shm_host.rs`)!
                let ops = crate::tbc_rest_ffi::shm_combiner::CCombOps {
                    same_group: mc_same_group,
                    apply: mc_apply_batch,
                    max_batch: 64,
                    gather_spins: 0,
                    apply_unlocked: false,
                };
                super::shm_host::sift_comb_submit(
                    a.p[0].cast(),
                    a.p[1],
                    &ops,
                    a.p[2],
                    a.p[3].cast(),
                    a.u[0] as usize,
                );
                SiftStatus::Ok
            }
            OP_PART_STRIPES | OP_PART_APPENDS => {
                let is_stripes = op == OP_PART_STRIPES;
                let cur = if is_stripes {
                    PART_STRIPES_SHM.with(Cell::get)
                } else {
                    PART_APPENDS_SHM.with(Cell::get)
                };
                if !cur.is_null() {
                    a.ret = cur as usize as u64;
                    return SiftStatus::Ok;
                }
                let mut raw = ptr::null_mut();
                let (name, size, init_fn): (*const c_char, usize, super::pg_syms::SiftDsmInitFn) =
                    if is_stripes {
                        (
                            c"sift_part_lock".as_ptr(),
                            SIFT_PART_LOCK_STRIPES * 128 + 128,
                            part_stripes_init,
                        )
                    } else {
                        (
                            c"sift_part_appends".as_ptr(),
                            SIFT_PART_APPEND_SLOTS * 128 + 128,
                            part_appends_init,
                        )
                    };
                st_try!(sift_rs_dsm_try(name, size, init_fn, true, 0, &mut raw, err));
                let aligned = (((raw as usize) + 127) & !127) as *mut c_void;
                if is_stripes {
                    PART_STRIPES_SHM.with(|c| c.set(aligned));
                    LWLockRegisterTranche(c_int::from(*aligned.cast::<u16>()), name);
                } else {
                    PART_APPENDS_SHM.with(|c| c.set(aligned));
                }
                a.ret = aligned as usize as u64;
                SiftStatus::Ok
            }
            OP_LWLOCK_ACQ_MODE => leaf_sub_shift(125, 0, a, err),
            OP_VAC_LOCK_SHARE => leaf_sub(125, 1, a, err),
            OP_LOCK_REL_EXT => leaf_sub(125, 2, a, err),
            OP_CAT_PRIME => leaf_sub(125, 3, a, err),
            OP_PAR_BARRIER_AW => leaf_sub(125, 4, a, err),
            OP_PAR_CV_SLEEP => leaf_sub(125, 5, a, err),
            OP_PAR_WAIT_FIN => leaf_sub(125, 6, a, err),
            OP_CHECK_RETHROW => leaf_sub(125, 7, a, err),
            OP_PART_LOCK_ACQ => {
                let kind = a.i[0];
                let mode = a.i[1];
                a.i[0] = 8;
                a.i[1] = kind;
                a.i[2] = mode;
                leaf(125, a, err)
            }
            OP_READS_CALL_MET => leaf(127, a, err),
            OP_READS_META_UPD => {
                a.u[0] = 33;
                leaf(128, a, err)
            }
            OP_HORIZON_REM => leaf_sub(129, 0, a, err),
            OP_HORIZON_COMPUTE => leaf_sub(129, 1, a, err),
            OP_EXTEND_BY_BATCH => leaf(136, a, err),
            OP_CHECK_SUBXACT => {
                let mut sa = SiftCrtLeafArgs::default();
                sa.p[0] = a.p[0];
                sa.p[1] = a.p[1];
                sa.p[2] = a.p[2];
                sa.u[0] = 32;
                st_try!(leaf(72, &mut sa, err));
                a.p[3] = sa.p[3];
                a.i[0] = sa.ret as i64;
                SiftStatus::Ok
            }
            OP_CHECK_PUT_PROB => {
                let ck = &*a.p[0].cast::<CSiftCheck>();
                let ed = &*a.p[1].cast::<CErrorDataHead>();
                let seg = a.u[0];
                let mut d2 = 0u64;
                let mut t1 = SiftCrtLeafArgs::default();
                t1.i[0] = 0;
                t1.p[0] = ed.message.cast();
                st_try!(leaf(25, &mut t1, err));
                let mut d3 = 0u64;
                if !ed.detail.is_null() {
                    let mut t2 = SiftCrtLeafArgs::default();
                    t2.i[0] = 0;
                    t2.p[0] = ed.detail.cast();
                    st_try!(leaf(25, &mut t2, err));
                    d3 = t2.ret;
                }
                d2 = t1.ret;
                let vals: [usize; 4] = [ck.relid as usize, seg as usize, d2 as usize, d3 as usize];
                let nulls = [false, seg == SIFT_CHECK_WHOLE, false, ed.detail.is_null()];
                let st = super::crt_put_srf_row(ck.rows, &vals, &nulls, err);
                FreeErrorData(a.p[1]);
                st
            }
            OP_CHECK_DISPATCH_REL => {
                let ck = a.p[0];
                let relid = a.u[0] as u32;
                let heapall = a.u[1] != 0;
                let am = super::leaf_q_ext::relid_relam(relid);
                let cat = &*sift_catalog();
                let sub = if am == cat.tbl_am {
                    0
                } else if super::pg_syms::sift_am_oid_is_derived(am) {
                    1
                } else if am == cat.col_am {
                    2
                } else {
                    3
                };
                let mut da = SiftCrtLeafArgs::default();
                da.i[0] = sub;
                da.p[0] = ck;
                da.u[0] = u64::from(relid);
                da.u[1] = u64::from(heapall);
                leaf(141, &mut da, err)
            }
            OP_CHECK_ONE_EXEC => {
                let (fc, relid, heapall, max_problems) =
                    (a.p[0], a.u[0] as u32, a.u[1] != 0, a.i[0] as c_int);
                let mut sa = SiftCrtLeafArgs::default();
                sa.p[0] = fc;
                st_try!(leaf_sub(21, 2, &mut sa, err));
                let rsi = sa.ret as usize as *mut c_void;
                let mut ca = SiftCrtLeafArgs::default();
                ca.u[0] = core::mem::size_of::<CSiftCheck>() as u64;
                st_try!(leaf_sub(4, 1, &mut ca, err));
                let ck = &mut *ca.ret.cast_ptr::<CSiftCheck>();
                (ck.relid, ck.rows, ck.max_problems, ck.cx) = (
                    relid,
                    rsi,
                    max_problems,
                    super::pg_syms::CurrentMemoryContext,
                );
                let mut ma = SiftCrtLeafArgs::default();
                ma.i[0] = 0;
                ma.p[0] = ck.cx;
                ma.p[1] = c"sift check".as_ptr().cast_mut().cast();
                st_try!(leaf(10, &mut ma, err));
                let scratch = ma.ret as usize as *mut c_void;
                let old = sift_crt_leaf_query(1, scratch, ptr::null(), 4) as usize as *mut c_void;
                let st = crate::r3_core_ffi::errctx_extlock::sift_rs_r3_check_relation(
                    (ck as *mut CSiftCheck).cast(),
                    relid,
                    heapall,
                    err,
                );
                let _ = sift_crt_leaf_query(1, old, ptr::null(), 4);
                MemoryContextDelete(scratch);
                st
            }
            OP_SUBXACT_WARN_FREE => SiftStatus::Ok,

            _ => super::leaf_op_par::dispatch_op_par(op, a, err),
        }
    }
}

unsafe extern "C" fn mc_same_group(
    a: *const crate::tbc_rest_ffi::shm_combiner::CCombHdr,
    b: *const crate::tbc_rest_ffi::shm_combiner::CCombHdr,
) -> bool {
    // SAFETY: delegates relation equality check to `sift_crt_mc_same_relation`.
    unsafe { super::runtime::sift_crt_mc_same_relation(a.cast(), b.cast()) }
}

unsafe extern "C" fn mc_apply_batch(
    ctx: *mut c_void,
    batch: *const *mut crate::tbc_rest_ffi::shm_combiner::CCombHdr,
    n: u32,
) {
    // SAFETY: extracts deltas, invokes `publish(ctx, deltas, n)`, finishes batch.
    unsafe {
        #[repr(C)]
        struct CAdapter {
            publish: unsafe extern "C" fn(*mut c_void, *const *const c_void, u32) -> u64,
            ctx: *mut c_void,
        }
        let ad = &*ctx.cast::<CAdapter>();
        let mut deltas = std::vec![ptr::null::<crate::r3_core_ffi::manifest_combiner::CManifestEntryDelta>(); n as usize];
        super::runtime::sift_crt_mc_extract_deltas(batch.cast(), n, deltas.as_mut_ptr());
        let ver = (ad.publish)(ad.ctx, deltas.as_ptr().cast(), n);
        super::runtime::sift_crt_mc_finish_batch(batch.cast(), n, ver);
    }
}

const _: () = {
    let _ = (LWLockInitialize, DefineCustomBoolVariable);
};
