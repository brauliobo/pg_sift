//! Part 1 throwing leaf op dispatcher (Writer / StreamWriter / StreamReader, OP 75..109).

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

unsafe fn wt_push_extent(
    owner: *mut c_void,
    arr: &mut *mut CSiftExtent,
    n: &mut c_int,
    cap: &mut c_int,
    ext: CSiftExtent,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: grows extent array in `owner`'s context and appends `ext`.
    unsafe {
        if *n >= *cap {
            let ncap = (*cap * 2).max(16);
            let mut ra = SiftCrtLeafArgs::default();
            ra.u[0] = (ncap as u64) * 8;
            if arr.is_null() {
                ra.p[0] = owner;
                st_try!(leaf_sub(4, 6, &mut ra, err));
            } else {
                ra.p[0] = (*arr).cast();
                st_try!(leaf_sub(4, 4, &mut ra, err));
            }
            *arr = ra.ret as usize as *mut CSiftExtent;
            *cap = ncap;
        }
        *(*arr).add(*n as usize) = ext;
        *n += 1;
        SiftStatus::Ok
    }
}

unsafe fn wt_bulk_write_buf(
    bulk: *mut c_void,
    blk: u64,
    page: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ba = SiftCrtLeafArgs::default();
    ba.p[0] = bulk;
    ba.p[1] = page;
    ba.u[0] = blk;
    // SAFETY: calls `smgr_bulk_write` via `case 245, i[0] = 1`.
    unsafe { leaf_sub(245, 1, &mut ba, err) }
}

unsafe fn wt_fill_layout_pages(wt: &CSiftWriteTarget, meta_pg: *mut u8, dir_pg: *mut u8) {
    // SAFETY: initializes block 0 (`SIFT_PT_META`) and block 1 (`SIFT_PT_DIRECTORY`).
    unsafe {
        sift_page_init_data(meta_pg.cast(), 1, 0);
        let extended = wt.meta[64..].iter().any(|&b| b != 0);
        let used = if extended { wt.meta.len() } else { 64 };
        ptr::copy_nonoverlapping(wt.meta.as_ptr(), meta_pg.add(24), used);
        sift_page_set_used(meta_pg.cast(), used as u16);
        sift_page_init_data(dir_pg.cast(), 2, 0);
        sift_page_set_used(dir_pg.cast(), 8);
    }
}

#[repr(C)]
struct CRangeStream {
    sr: *const CSiftStreamReader,
    page: u32,
    end: u32,
    cur: c_int,
}

unsafe extern "C" fn r3_sr_range_cb(
    _stream: *mut c_void,
    private_data: *mut c_void,
    _per_buffer_data: *mut c_void,
) -> u32 {
    // SAFETY: reads next block in `[page, end)` using local cursor without touching `sr.stream`.
    unsafe {
        let r = &mut *private_data.cast::<CRangeStream>();
        if r.page >= r.end {
            return sift_abi::pg::INVALID_BLOCK_NUMBER;
        }
        let p = r.page;
        r.page = p + 1;
        super::io_stream::sift_crt_sr_page_block(r.sr.cast(), p, &raw mut r.cur)
    }
}

unsafe fn sr_walk_range(
    sr: &mut CSiftStreamReader,
    first: u32,
    end: u32,
    err: *mut SiftErrBuf,
    mut on_buf: impl FnMut(c_int, *mut SiftErrBuf) -> SiftStatus,
) -> SiftStatus {
    let mut st_r = CRangeStream {
        sr: sr as *const CSiftStreamReader,
        page: first,
        end,
        cur: sr.cur,
    };
    let mut ba = SiftCrtLeafArgs::default();
    ba.i[0] = 7;
    ba.p[0] = sr.index;
    ba.p[1] = sr.bas;
    ba.p[2] = r3_sr_range_cb as *mut c_void;
    ba.p[3] = (&raw mut st_r).cast();
    ba.u[0] = 1; // READ_STREAM_FULL
    ba.u[1] = 0;
    unsafe {
        st_try!(leaf(21, &mut ba, err));
        let s = ba.ret as usize as *mut c_void;
        loop {
            let mut na = SiftCrtLeafArgs::default();
            na.p[0] = s;
            na.u[0] = 0;
            let st = leaf(94, &mut na, err);
            if st != SiftStatus::Ok {
                read_stream_end(s);
                return st;
            }
            let buf = na.i[0] as c_int;
            if buf == INVALID_BUFFER {
                break;
            }
            let st2 = on_buf(buf, err);
            if st2 != SiftStatus::Ok {
                read_stream_end(s);
                return st2;
            }
        }
        read_stream_end(s);
        sr.cur = st_r.cur;
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn dispatch_op_io(
    op: u32,
    a: &mut SiftCrtLeafArgs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates IO leaf ops under `SIFT_HOST_TRY`.
    unsafe {
        match op {
            // ---- Writer & StreamWriter ----
            OP_WT_BEGIN => {
                let index = a.p[0];
                let mode = a.i[0] as c_int;
                let mut pa = SiftCrtLeafArgs::default();
                pa.i[0] = 1; // palloc0
                pa.u[0] = core::mem::size_of::<CSiftWriteTarget>() as u64;
                st_try!(leaf(4, &mut pa, err));
                let wt = &mut *pa.ret.cast_ptr::<CSiftWriteTarget>();
                wt.index = index;
                wt.mode = mode;
                if mode != 1 {
                    // BULK (0), INIT (2), or LAYOUT (3)
                    let fork = if mode == 2 { 3 } else { 0 }; // INIT_FORKNUM=3, MAIN_FORKNUM=0
                    if mode != 3 {
                        let mut ba = SiftCrtLeafArgs::default();
                        ba.p[0] = index;
                        ba.i[1] = fork;
                        st_try!(leaf_sub(245, 0, &mut ba, err));
                        wt.bulk = ba.ret as usize as *mut c_void;
                    }
                    wt.next = 2; // FIRST_DATA_BLKNO
                }
                a.ret = (wt as *mut CSiftWriteTarget) as usize as u64;
                SiftStatus::Ok
            }
            OP_WT_INIT_META_EX => {
                let wt = &mut *a.p[0].cast::<CSiftWriteTarget>();
                crate::r3_f1_ct_ffi::core_store::sift_dir_memo_drop(wt.index);
                crate::r3_f1_ct_ffi::core_dirchain_memo::sift_dirchain_memo_drop(wt.index);
                ptr::write_bytes(wt.meta.as_mut_ptr(), 0, wt.meta.len());
                let (k1_bits, b_bits) = if a.i[0] == 1 && !a.p[1].is_null() {
                    let opts = a.p[1].cast::<u8>();
                    let k1 = (*opts.add(16).cast::<f64>()) as f32;
                    let b = (*opts.add(24).cast::<f64>()) as f32;
                    (k1.to_bits(), b.to_bits())
                } else {
                    (a.u[0] as u32, a.u[1] as u32)
                };
                let m = wt.meta.as_mut_ptr();
                *m.add(0).cast::<u32>() = 0x5349_4654; // SIFT_MAGIC
                *m.add(4).cast::<u16>() = 1; // SIFT_FORMAT_MAJOR
                *m.add(6).cast::<u16>() = 2; // SIFT_FORMAT_MINOR_BASE
                *m.add(8).cast::<u32>() = k1_bits;
                *m.add(12).cast::<u32>() = b_bits;
                *m.add(16).cast::<u32>() = a.u[2] as u32; // analyzer_hash
                *m.add(20).cast::<u32>() = a.u[3] as u32; // flags
                *m.add(24).cast::<u64>() = 1; // next_gen
                *m.add(48).cast::<u32>() = 0xFFFF_FFFF; // freelist_head = InvalidBlockNumber
                if a.i[0] == 1 && !a.p[2].is_null() {
                    let cfg_bytes = core::ffi::CStr::from_ptr(a.p[2].cast()).to_bytes();
                    if !cfg_bytes.is_empty() {
                        let n = cfg_bytes.len().min(127);
                        ptr::copy_nonoverlapping(cfg_bytes.as_ptr(), m.add(268), n);
                        *m.add(268 + n) = 0;
                        *m.add(6).cast::<u16>() = 5; // SIFT_FORMAT_MINOR_CONFIG
                    }
                }
                wt.have_meta = true;
                SiftStatus::Ok
            }
            OP_WT_SHARED_TAKE => {
                let wt = &mut *a.p[0].cast::<CSiftWriteTarget>();
                let mut ba = SiftCrtLeafArgs::default();
                ba.i[1] = 0; // alloc_blocks
                ba.p[0] = wt.index;
                ba.u[0] = a.u[0];
                ba.u[1] = a.u[1];
                st_try!(leaf_sub(245, 6, &mut ba, err));
                let (start, got) = (ba.ret as u32, ba.u[3] as u32);
                let owner = wt.index;
                st_try!(wt_push_extent(
                    owner,
                    &mut wt.taken,
                    &mut wt.ntaken,
                    &mut wt.maxtaken,
                    CSiftExtent {
                        start,
                        nblocks: got
                    },
                    err
                ));
                a.u[2] = u64::from(start);
                a.u[3] = u64::from(got);
                SiftStatus::Ok
            }
            OP_WT_RESERVE_BELOW => {
                let wt = &mut *a.p[0].cast::<CSiftWriteTarget>();
                let mut ba = SiftCrtLeafArgs::default();
                ba.i[1] = 1; // alloc_blocks_below
                ba.p[0] = wt.index;
                ba.u[0] = a.u[0];
                ba.u[1] = a.u[1];
                ba.u[2] = a.u[2];
                st_try!(leaf_sub(245, 6, &mut ba, err));
                a.ret = ba.ret;
                a.u[3] = ba.u[3];
                SiftStatus::Ok
            }
            OP_WT_SPARE_PUSH => {
                let wt = &mut *a.p[0].cast::<CSiftWriteTarget>();
                let owner = (wt as *mut CSiftWriteTarget).cast();
                wt_push_extent(
                    owner,
                    &mut wt.spare,
                    &mut wt.nspare,
                    &mut wt.maxspare,
                    CSiftExtent {
                        start: a.u[0] as u32,
                        nblocks: a.u[1] as u32,
                    },
                    err,
                )
            }
            OP_WT_LOG_BATCH => {
                let wt = &*a.p[0].cast::<CSiftWriteTarget>();
                let blknos = core::slice::from_raw_parts(a.p[1].cast::<u32>(), a.i[0] as usize);
                let pages_base = a.p[2].cast::<u8>();
                let n = blknos.len();
                let mut bufs = [0i32; 16];
                let mut srcs = [ptr::null_mut::<c_char>(); 16];
                for i in 0..n {
                    let mut na = SiftCrtLeafArgs::default();
                    na.i[0] = 9; // new_locked
                    na.p[0] = wt.index;
                    na.u[0] = u64::from(blknos[i]);
                    st_try!(leaf(245, &mut na, err));
                    bufs[i] = na.ret as i32;
                    srcs[i] = pages_base.add(i * 8192).cast();
                }
                let mut la = SiftCrtLeafArgs::default();
                la.p[0] = wt.index;
                la.p[1] = bufs.as_mut_ptr().cast();
                la.p[2] = srcs.as_mut_ptr().cast();
                la.i[0] = n as i64;
                let st = leaf(114, &mut la, err);
                for &b in &bufs[..n] {
                    UnlockReleaseBuffer(b);
                }
                st
            }
            OP_WT_PUT_BULK => {
                let wt = &*a.p[0].cast::<CSiftWriteTarget>();
                wt_bulk_write_buf(wt.bulk, a.u[0], a.p[1], err)
            }
            OP_WT_GET_PAGE => {
                let wt = &*a.p[0].cast::<CSiftWriteTarget>();
                if !wt.bulk.is_null() {
                    let mut ba = SiftCrtLeafArgs::default();
                    ba.p[0] = wt.bulk;
                    st_try!(leaf_sub(245, 3, &mut ba, err));
                    a.ret = ba.ret;
                } else {
                    a.ret = a.p[1] as usize as u64;
                }
                SiftStatus::Ok
            }
            OP_WT_PUT_PAGE => {
                let wt = &*a.p[0].cast::<CSiftWriteTarget>();
                if !wt.bulk.is_null() {
                    let mut ba = SiftCrtLeafArgs::default();
                    ba.p[0] = wt.bulk;
                    st_try!(leaf_sub(245, 3, &mut ba, err));
                    let dst = ba.ret as usize as *mut u8;
                    ptr::copy_nonoverlapping(a.p[1].cast::<u8>(), dst, 8192);
                    wt_bulk_write_buf(wt.bulk, a.u[0], dst.cast(), err)
                } else {
                    let blk = a.u[0] as u32;
                    let mut la = SiftCrtLeafArgs::default();
                    la.p[0] = a.p[0];
                    la.p[1] = (&raw const blk).cast_mut().cast();
                    la.p[2] = a.p[1];
                    la.i[0] = 1;
                    dispatch_op_io(OP_WT_LOG_BATCH, &mut la, err)
                }
            }
            OP_WT_FINISH_LAYOUT => {
                let wt = &mut *a.p[0].cast::<CSiftWriteTarget>();
                *wt.meta.as_mut_ptr().add(52).cast::<u32>() = wt.next;
                #[repr(C, align(4096))]
                struct AlignedPage([u8; 8192]);
                let mut meta_pg = AlignedPage([0u8; 8192]);
                let mut dir_pg = AlignedPage([0u8; 8192]);
                wt_fill_layout_pages(wt, meta_pg.0.as_mut_ptr(), dir_pg.0.as_mut_ptr());
                let mut la = SiftCrtLeafArgs::default();
                la.p[0] = wt.index;
                la.p[1] = meta_pg.0.as_mut_ptr().cast();
                la.p[2] = dir_pg.0.as_mut_ptr().cast();
                leaf_sub(245, 5, &mut la, err)
            }
            OP_WT_FINISH_BULK => {
                let wt = &mut *a.p[0].cast::<CSiftWriteTarget>();
                if !wt.bulk.is_null() {
                    if wt.nspare > 0 && !wt.spare.is_null() {
                        const FL_CAP: usize = 509;
                        let nsp = wt.nspare as usize;
                        let k = nsp.div_ceil(FL_CAP);
                        let first_fl = wt.next;
                        wt.next = wt.next.wrapping_add(k as u32);
                        for i in 0..k {
                            let mut fb = SiftCrtLeafArgs::default();
                            fb.p[0] = wt.bulk;
                            st_try!(leaf_sub(245, 3, &mut fb, err));
                            let fp = fb.ret as usize as *mut u8;
                            sift_page_init_data(fp.cast(), 8, 0); // SIFT_PT_FREELIST=8
                            let start_idx = i * FL_CAP;
                            let cnt = (nsp - start_idx).min(FL_CAP);
                            let next_blk = if i + 1 < k {
                                first_fl + (i as u32) + 1
                            } else {
                                0xFFFF_FFFF
                            };
                            *fp.add(24).cast::<u32>() = next_blk;
                            *fp.add(28).cast::<u32>() = cnt as u32;
                            for j in 0..cnt {
                                let e = *wt.spare.add(start_idx + j);
                                let dst = fp.add(32 + j * 16);
                                *dst.cast::<u32>() = e.start;
                                *dst.add(4).cast::<u32>() = e.nblocks;
                                *dst.add(8).cast::<u64>() = 0; // freed_xid = Invalid
                            }
                            sift_page_set_used(fp.cast(), (8 + cnt * 16) as u16);
                            st_try!(wt_bulk_write_buf(
                                wt.bulk,
                                u64::from(first_fl + i as u32),
                                fp.cast(),
                                err
                            ));
                        }
                        *wt.meta.as_mut_ptr().add(48).cast::<u32>() = first_fl;
                        wt.nspare = 0;
                    }
                    *wt.meta.as_mut_ptr().add(52).cast::<u32>() = wt.next;
                    let mut mb = SiftCrtLeafArgs::default();
                    mb.p[0] = wt.bulk;
                    st_try!(leaf_sub(245, 3, &mut mb, err));
                    let mp = mb.ret as usize as *mut u8;
                    let mut db = SiftCrtLeafArgs::default();
                    db.p[0] = wt.bulk;
                    st_try!(leaf_sub(245, 3, &mut db, err));
                    let dp = db.ret as usize as *mut u8;
                    wt_fill_layout_pages(wt, mp, dp);
                    st_try!(wt_bulk_write_buf(wt.bulk, 0, mp.cast(), err));
                    st_try!(wt_bulk_write_buf(wt.bulk, 1, dp.cast(), err));
                    let mut fa = SiftCrtLeafArgs::default();
                    fa.p[0] = wt.bulk;
                    st_try!(leaf_sub(245, 2, &mut fa, err));
                    wt.bulk = ptr::null_mut();
                }
                SiftStatus::Ok
            }
            OP_WT_STORE_UPDATE_REL => {
                let wt = &mut *a.p[0].cast::<CSiftWriteTarget>();
                let (ptr_e, n_e) = if !a.p[1].is_null() {
                    (a.p[1], a.i[0] as c_int)
                } else {
                    (wt.taken.cast(), wt.ntaken)
                };
                if n_e > 0 && !ptr_e.is_null() {
                    let mut sa = SiftCrtLeafArgs::default();
                    sa.p[0] = wt.index;
                    sa.p[1] = ptr_e;
                    sa.i[1] = i64::from(n_e);
                    st_try!(leaf_sub(245, 7, &mut sa, err));
                }
                if a.p[1].is_null() {
                    wt.ntaken = 0;
                    wt.nspare = 0;
                }
                SiftStatus::Ok
            }
            OP_WT_PUBLISH => leaf_sub(245, 8, a, err),
            OP_SW_EXTLIST_ADD => leaf_sub(88, 0, a, err),
            OP_SW_CALL_EMIT => leaf_sub(88, 1, a, err),
            OP_SW_SPOOL_WRITE => leaf_sub(88, 2, a, err),

            // ---- StreamReader ----
            OP_SR_INIT_ENV => {
                let nextents = a.i[0] as usize;
                let mcxt = super::pg_syms::CurrentMemoryContext;
                let mut pa = SiftCrtLeafArgs::default();
                pa.i[0] = 0;
                pa.p[0] = mcxt;
                pa.u[0] = ((nextents + 1) * 4) as u64;
                st_try!(leaf(4, &mut pa, err));
                a.p[0] = mcxt;
                a.p[1] = sift_maint_ring;
                a.p[2] = pa.ret as usize as *mut c_void;
                SiftStatus::Ok
            }
            OP_SR_STREAM_BEGIN => {
                let sr = &mut *a.p[0].cast::<CSiftStreamReader>();
                if !sr.stream.is_null() {
                    read_stream_end(sr.stream);
                    sr.stream = ptr::null_mut();
                }
                sr.pf_page = a.u[0] as u32;
                sr.pf_end = a.u[1] as u32;
                let full = a.u[2] != 0;
                let old_cx =
                    sift_crt_leaf_query(1, sr.mcxt, ptr::null(), 4) as usize as *mut c_void;
                let mut ba = SiftCrtLeafArgs::default();
                ba.i[0] = 7;
                ba.p[0] = sr.index;
                ba.p[1] = sr.bas;
                ba.p[2] = r3_sr_stream_cb as *mut c_void;
                ba.p[3] = (sr as *mut CSiftStreamReader).cast();
                ba.u[0] = if full { 1 } else { 0 }; // READ_STREAM_FULL vs DEFAULT
                ba.u[1] = 4; // sizeof(uint32) per_buffer_data
                let st = leaf(21, &mut ba, err);
                let _ = sift_crt_leaf_query(1, old_cx, ptr::null(), 4);
                st_try!(st);
                sr.stream = ba.ret as usize as *mut c_void;
                SiftStatus::Ok
            }
            OP_SR_STREAM_NEXT => {
                let sr = &mut *a.p[0].cast::<CSiftStreamReader>();
                let mut na = SiftCrtLeafArgs::default();
                na.p[0] = sr.stream;
                na.u[0] = 1;
                st_try!(leaf(94, &mut na, err));
                a.i[0] = na.i[0];
                a.u[0] = na.u[1];
                SiftStatus::Ok
            }
            OP_SR_READ_RANGE => {
                let sr = &mut *a.p[0].cast::<CSiftStreamReader>();
                sr_walk_range(sr, a.u[0] as u32, a.u[1] as u32, err, |buf, _| {
                    ReleaseBuffer(buf);
                    SiftStatus::Ok
                })
            }
            OP_SR_COPY_STREAM => {
                let sr = &mut *a.p[0].cast::<CSiftStreamReader>();
                let dst = a.p[1].cast::<u8>();
                let mut in_off = a.u[2] as usize;
                let mut left = a.u[3] as usize;
                let mut out_off = 0usize;
                let (index, gen_id) = (sr.index, sr.gen_id);
                sr_walk_range(sr, a.u[0] as u32, a.u[1] as u32, err, |buf, eb| {
                    let take = left.min(SIFT_PAGE_PAYLOAD - in_off);
                    let mut la = SiftCrtLeafArgs::default();
                    la.p[0] = index;
                    la.i[0] = i64::from(buf);
                    la.i[1] = 4; // SIFT_PT_DATA
                    la.u[0] = gen_id;
                    la.u[2] = 1;
                    la.u[3] = 1;
                    let st = leaf(98, &mut la, eb);
                    if st != SiftStatus::Ok {
                        UnlockReleaseBuffer(buf);
                        return st;
                    }
                    let used = la.u[1] as usize;
                    if in_off.saturating_add(take) > used {
                        UnlockReleaseBuffer(buf);
                        return set_pg_err(
                            eb,
                            super::pg_sqlstate(b"XX002"),
                            "Read past the written bytes of segment data page.",
                            None,
                            None,
                        );
                    }
                    let data = la.ret as usize as *const u8;
                    ptr::copy_nonoverlapping(data.add(in_off), dst.add(out_off), take);
                    UnlockReleaseBuffer(buf);
                    out_off += take;
                    left -= take;
                    in_off = 0;
                    SiftStatus::Ok
                })
            }
            OP_SR_READ_BUF => {
                st_try!(leaf(97, a, err));
                a.u[0] = a.u[2];
                SiftStatus::Ok
            }
            OP_SR_LOCK_CHECK => {
                let sr = &mut *a.p[0].cast::<CSiftStreamReader>();
                let in_off = a.u[0] as usize;
                let len = a.u[1] as usize;
                let mut la = SiftCrtLeafArgs::default();
                la.p[0] = sr.index;
                la.i[0] = i64::from(sr.buf);
                la.i[1] = 4; // SIFT_PT_SEGDATA
                la.u[0] = sr.gen_id;
                la.u[2] = u64::from(!sr.locked);
                la.u[3] = 1;
                st_try!(leaf(98, &mut la, err));
                sr.locked = true;
                let used = la.u[1] as usize;
                if in_off.saturating_add(len) > used {
                    LockBuffer(sr.buf, BUFFER_LOCK_UNLOCK);
                    sr.locked = false;
                    return set_pg_err(
                        err,
                        super::pg_sqlstate(b"XX002"),
                        "Segment data page is shorter than requested.",
                        None,
                        None,
                    );
                }
                a.ret = (la.ret as usize + in_off) as u64;
                SiftStatus::Ok
            }
            OP_SR_READ_RANGES => {
                let sr = &*a.p[0].cast::<CSiftStreamReader>();
                let ranges =
                    core::slice::from_raw_parts(a.p[1].cast::<CSrRange>(), a.i[0] as usize);
                let mut reads = 0u64;
                for r in ranges {
                    let first = (r.off / SIFT_PAGE_PAYLOAD as u64) as u32;
                    let end = (r
                        .off
                        .saturating_add(r.len)
                        .div_ceil(SIFT_PAGE_PAYLOAD as u64)) as u32;
                    let mut p = first;
                    while p < end {
                        let mut cur = 0i32;
                        let blk = super::io_stream::sift_crt_sr_page_block(
                            (sr as *const CSiftStreamReader).cast(),
                            p,
                            &mut cur,
                        );
                        let mut ra = SiftCrtLeafArgs::default();
                        ra.p[0] = sr.index;
                        ra.u[0] = u64::from(blk);
                        ra.u[1] = 0;
                        st_try!(leaf(97, &mut ra, err));
                        if ra.i[0] as c_int != INVALID_BUFFER {
                            ReleaseBuffer(ra.i[0] as c_int);
                            reads += 1;
                        }
                        p += 1;
                    }
                }
                a.ret = reads;
                SiftStatus::Ok
            }
            OP_SR_MULTI_WAVE => {
                let sr = &*a.p[0].cast::<CSiftStreamReader>();
                let blks = core::slice::from_raw_parts(a.p[1].cast::<u32>(), a.i[0] as usize);
                for &blk in blks {
                    let mut ra = SiftCrtLeafArgs::default();
                    ra.p[0] = sr.index;
                    ra.u[0] = u64::from(blk);
                    ra.u[1] = 0;
                    st_try!(leaf(97, &mut ra, err));
                    if ra.i[0] as c_int != INVALID_BUFFER {
                        ReleaseBuffer(ra.i[0] as c_int);
                    }
                }
                SiftStatus::Ok
            }

            _ => SiftStatus::Ok,
        }
    }
}
