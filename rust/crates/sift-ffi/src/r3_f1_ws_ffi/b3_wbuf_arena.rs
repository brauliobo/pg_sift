#![allow(unused_imports, dead_code)]
//! Rust orchestration for Format 1 write-buffer PG hooks (`r3_b_*`, replacing `f1_pg_wbuf.c`).
#![allow(unused_imports, dead_code)]

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::ffi::{CItemPointerData, CRelFileLocator};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::am_table_ffi::col_api::{SiftColDef, SiftColSchema};
use crate::am_table_ffi::f1_dict::SiftColValueC;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::SiftColBatchC;
use crate::flip2_f1::batch::SiftColRowC;
use crate::r3_col_ffi::pg_prim::{
    CpgCall, sift_cpg_dir_free, sift_cpg_dir_read, sift_cpg_mcxt_create, sift_cpg_now_ts,
    sift_cpg_palloc, sift_cpg_pfree, sift_cpg_rel_close, sift_cpg_rel_indrelid,
};
use crate::r3_f1_bm_ffi::leaf_b1::{b1_op, sift_r3_dir_segs_raw_ptr};
use crate::r3_f1_bm_ffi::leaf_b2::{b2_op, b2_q};
use crate::r3_f1_ct_ffi::core_f1_lane_write::sift_lane_read_header;
use crate::r3_f1_ct_ffi::core_lane::{
    sift_lane_npages, sift_rs_f1_lane_blocks, sift_rs_f1_lane_refresh, sift_rs_f1_lane_verify,
};
use crate::r3_f1_ct_ffi::core_tomb_journal::{
    sift_rs_f1_lane_bulkdelete, sift_rs_f1_lane_iter_init, sift_rs_f1_lane_iter_next,
};
use crate::r3_f1_ws_ffi::leaf_b3::{b3_op, b3_q, b3_spin};
use crate::r3_f1_ws_ffi::wbuf::SiftSegEntryC;
use crate::r3_f1_ws_ffi::wbuf::arena::{
    ARENA_PAGE, ARENA_SEG_PAGES, ARENA_SLOTS, ArenaC, sift_rs_wbuf_arena_full,
    sift_rs_wbuf_arena_put,
};
use crate::r3_f1_ws_ffi::wbuf::core_wbuf::{
    sift_rs_cwbuf_invalidate_plans, sift_rs_wbuf_encode_row,
};
use crate::r3_f1_ws_ffi::wbuf::lookup::{
    sift_rs_wbuf_collect_rows, sift_rs_wbuf_flag_row, sift_rs_wbuf_verify_page,
};
use crate::r3_f1_ws_ffi::wbuf::{
    ARENA_GONE, RefRowC, SIFT_COL_FORMAT_REFBUF, SIFT_COLR_CONT, SiftCWbufHintC, SiftCWbufReaderC,
    SiftLaneIterC, WbufKeyC, wbuf_hs, wbuf_room,
};

use super::b3_wbuf::*;

pub(crate) unsafe fn r3_b_tuplesort_begin_try(
    budget_kb: c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    c.i[1] = i64::from(budget_kb);
    let st = unsafe { b3_op(125, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as usize as *mut c_void };
    }
    st
}

pub(crate) unsafe fn r3_b_tuplesort_put_try(
    ts: *mut c_void,
    rec: *const u8,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 1;
    c.p[0] = ts;
    c.p[1] = rec.cast_mut().cast();
    c.u[0] = len as u64;
    unsafe { b3_op(125, &mut c, err) }
}

pub(crate) unsafe fn r3_b_tuplesort_sort_try(ts: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 2;
    c.p[0] = ts;
    unsafe { b3_op(125, &mut c, err) }
}

pub(crate) unsafe fn r3_b_tuplesort_get_try(
    ts: *mut c_void,
    ptr_out: *mut *mut u8,
    len_out: *mut usize,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 3;
    c.p[0] = ts;
    let st = unsafe { b3_op(125, &mut c, err) };
    if st == SiftStatus::Ok {
        let got = c.u[0] != 0;
        unsafe { *got_out = got };
        if got {
            unsafe {
                *ptr_out = c.p[1].cast();
                *len_out = c.u[1] as usize;
            }
        }
    }
    st
}

pub(crate) unsafe fn r3_b_tuplesort_rescan_try(
    ts: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 4;
    c.p[0] = ts;
    unsafe { b3_op(125, &mut c, err) }
}

pub(crate) unsafe fn r3_b_tuplesort_end_try(ts: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 5;
    c.p[0] = ts;
    unsafe { b3_op(125, &mut c, err) }
}

pub(crate) unsafe fn r3_b_cbatch_create_try(
    cx: *mut HostMemCtx,
    schema: *const SiftColSchema,
    out: *mut *mut SiftColBatchC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    c.p[0] = cx.cast();
    c.p[1] = schema.cast_mut().cast();
    let st = unsafe { b3_op(126, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as usize as *mut SiftColBatchC };
    }
    st
}

pub(crate) unsafe fn r3_b_cbatch_reset_try(
    b: *mut SiftColBatchC,
    sb: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 1;
    c.p[0] = b.cast();
    c.u[0] = u64::from(sb);
    unsafe { b3_op(126, &mut c, err) }
}

pub(crate) unsafe fn r3_b_cbatch_add_try(
    b: *mut SiftColBatchC,
    row: *const SiftColRowC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 2;
    c.p[0] = b.cast();
    c.p[1] = row.cast_mut().cast();
    unsafe { b3_op(126, &mut c, err) }
}

pub(crate) unsafe fn r3_b_cbatch_mark_dead_try(
    b: *mut SiftColBatchC,
    keys: *const u64,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 3;
    c.p[0] = b.cast();
    c.p[1] = keys.cast_mut().cast();
    c.i[1] = i64::from(n);
    unsafe { b3_op(126, &mut c, err) }
}

pub(crate) unsafe fn r3_b_cache_create_context_try(
    name: *const c_char,
    out: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 12;
    c.p[0] = name.cast_mut().cast();
    let st = unsafe { b3_op(95, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as usize as *mut HostMemCtx };
    }
    st
}

#[inline]
pub(crate) unsafe extern "C" fn r3_b_cache_register_lookup() {
    let mut q = CpgCall::default();
    q.i[0] = 16;
    q.i[1] = 1;
    unsafe { b3_q(17, &mut q) };
}

#[inline]
pub(crate) unsafe extern "C" fn r3_b_cache_register_sets() {
    let mut q = CpgCall::default();
    q.i[0] = 16;
    q.i[1] = 2;
    unsafe { b3_q(17, &mut q) };
}

pub(crate) unsafe fn r3_b_cache_commit_try(out: *mut bool, err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 5;
    let st = unsafe { b3_op(126, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn r3_b_allocset_cache_try(
    parent: *mut HostMemCtx,
    name: *const c_char,
    out: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_cpg_mcxt_create(parent.cast(), name, true, out.cast(), err) }
}

pub(crate) unsafe fn r3_b_gen_context_create_try(
    _name: *const c_char,
    out: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 7;
    let st = unsafe { b3_op(126, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as usize as *mut HostMemCtx };
    }
    st
}

#[inline]
pub(crate) unsafe fn r3_b_mcxt_set_parent(child: *mut HostMemCtx, parent: *mut HostMemCtx) {
    unsafe { MemoryContextSetParent(child.cast(), parent.cast()) };
}

#[inline]
pub(crate) unsafe fn r3_b_mcxt_mem_allocated(cx: *mut HostMemCtx) -> i64 {
    unsafe { MemoryContextMemAllocated(cx.cast(), true) as i64 }
}

unsafe extern "C" fn collect_rows_rs_cb(
    arg: *mut c_void,
    page: *mut c_void,
    offs: *mut usize,
    tids: *mut CItemPointerData,
) -> c_int {
    let w = unsafe { &*arg.cast::<PageWalkC>() };
    let mut n = 0 as c_int;
    unsafe {
        crate::r3_core_ffi::pg_rs_call(w.index, |eb| {
            sift_rs_wbuf_collect_rows(w.index, w.hs, page.cast(), offs, tids, &mut n, eb)
        });
    }
    n
}

unsafe extern "C" fn flag_row_rs_cb(page: *mut c_void, off: usize) {
    unsafe { sift_rs_wbuf_flag_row(page.cast(), off) };
}

unsafe extern "C" fn verify_page_rs_cb(arg: *mut c_void, page: *mut u8, blk: u32) {
    let w = unsafe { &*arg.cast::<PageWalkC>() };
    unsafe {
        crate::r3_core_ffi::pg_rs_call(w.index, |eb| {
            sift_rs_wbuf_verify_page(w.index, w.hs, w.schema, page, blk, eb)
        });
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_b_lane_bulkdelete_try(
    index: *mut c_void,
    entry: *const SiftSegEntryC,
    hs: usize,
    recsize0: usize,
    cb: unsafe extern "C" fn(*mut CItemPointerData, *mut c_void) -> bool,
    cbstate: *mut c_void,
    stats: *mut c_void,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut page = ptr::null_mut();
    let st = unsafe { sift_cpg_palloc(ptr::null_mut(), BLCKSZ, false, &mut page, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut w = PageWalkC {
        index,
        hs,
        schema: ptr::null(),
    };
    let st = unsafe {
        sift_rs_f1_lane_bulkdelete(
            index,
            entry.cast(),
            hs,
            recsize0,
            page.cast(),
            collect_rows_rs_cb,
            flag_row_rs_cb,
            (&raw mut w).cast(),
            cb,
            cbstate,
            stats.cast(),
            out,
            err,
        )
    };
    unsafe { sift_cpg_pfree(page) };
    st
}

pub(crate) unsafe fn r3_b_lane_extents_try(
    index: *mut c_void,
    entry: *const SiftSegEntryC,
    n: *mut c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut blks: *mut u32 = ptr::null_mut();
    let mut nb = 0 as c_int;
    let st = unsafe { sift_rs_f1_lane_blocks(index, entry.cast(), &mut nb, &mut blks, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    // `sift_lane_extents` compresses sorted blocks into extents via `sift_rs_extents_of_blocks`
    let mut ne = 0 as c_int;
    let mut exts = ptr::null_mut();
    let st = unsafe {
        crate::r3_f1_ct_ffi::core_lane::sift_rs_f1_blocks_to_extents(
            blks,
            nb,
            (*entry.cast::<crate::r3_f1_ct_ffi::CSiftSegEntry>()).header_blk,
            &mut ne,
            &mut exts,
            err,
        )
    };
    // `sift_rs_f1_blocks_to_extents` frees `blks` internally (matches `sift_blocks_to_extents`).
    if st == SiftStatus::Ok {
        unsafe {
            *n = ne;
            *out = exts.cast();
        }
    }
    st
}

pub(crate) unsafe fn r3_b_lane_npages_try(
    index: *mut c_void,
    entry: *const SiftSegEntryC,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut hdr = unsafe { core::mem::zeroed() };
    let st = unsafe {
        crate::r3_f1_ct_ffi::core_f1_lane_ops::lane_read_header_rs(
            index,
            &*entry.cast(),
            &mut hdr,
            err,
        )
    };
    if st == SiftStatus::Ok {
        unsafe { *out = u64::from(sift_lane_npages(&hdr)) };
    }
    st
}

pub(crate) unsafe fn r3_b_lane_verify_try(
    index: *mut c_void,
    entry: *const SiftSegEntryC,
    hs: usize,
    schema: *const SiftColSchema,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut w = PageWalkC { index, hs, schema };
    unsafe {
        sift_rs_f1_lane_verify(
            index,
            entry.cast(),
            hs,
            verify_page_rs_cb as *const c_void,
            (&raw mut w).cast(),
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn r3_b_historic_snapshot_active() -> bool {
    unsafe { HistoricSnapshotActive() }
}

pub(crate) unsafe fn r3_b_relid_by_filenumber_try(
    spc: u32,
    relnum: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    c.u[0] = u64::from(spc);
    c.u[1] = u64::from(relnum);
    let st = unsafe { b3_op(127, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as u32 };
    }
    st
}

pub(crate) unsafe fn r3_b_reloid_exists_try(
    oid: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.u[0] = u64::from(oid);
    let st = unsafe { b2_op(147, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn r3_b_pend_check_slots_try(
    index: *mut c_void,
    rows: *const u8,
    total: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 9;
    c.p[0] = index;
    c.p[1] = rows.cast_mut().cast();
    c.u[0] = total as u64;
    unsafe { b3_op(126, &mut c, err) }
}

pub(crate) unsafe fn r3_b_seal_limit_try(
    index: *mut c_void,
    limit_pages: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (mut snap, mut segs, mut nsegs, mut ver, mut meta) = (
        ptr::null_mut(),
        ptr::null_mut(),
        0 as c_int,
        0u64,
        ptr::null_mut(),
    );
    let st = unsafe {
        sift_cpg_dir_read(
            index, &mut snap, &mut segs, &mut nsegs, &mut ver, &mut meta, err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut limit = limit_pages;
    let mut res = SiftStatus::Ok;
    for i in 0..(nsegs.max(0) as usize) {
        let e = unsafe { &*segs.add(i) };
        if e.kind == SIFT_SEG_WBUF_OPEN {
            let mut full = false;
            res = unsafe {
                sift_rs_wbuf_arena_full(index, e.seg_gen, (limit as usize) * BLCKSZ, &mut full, err)
            };
            if res != SiftStatus::Ok {
                break;
            }
            if full {
                limit = 0;
            }
        }
    }
    unsafe { sift_cpg_dir_free(snap) };
    if res == SiftStatus::Ok {
        unsafe { *out = limit };
    }
    res
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_b_lane_seal_try(
    index: *mut c_void,
    force: bool,
    hs: usize,
    format: u16,
    limit: u32,
    quarter: bool,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 10;
    c.p[0] = index;
    c.b[0] = force;
    c.b[1] = quarter;
    c.u[0] = hs as u64;
    c.u[1] = u64::from(format);
    c.u[2] = u64::from(limit);
    let st = unsafe { b3_op(123, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] };
    }
    st
}

pub(crate) unsafe fn r3_b_lane_rotate_try(
    index: *mut c_void,
    hs: usize,
    format: u16,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 11;
    c.p[0] = index;
    c.u[0] = hs as u64;
    c.u[1] = u64::from(format);
    let st = unsafe { b3_op(123, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] };
    }
    st
}

pub(crate) unsafe fn r3_b_lane_flag_sealed_try(
    index: *mut c_void,
    entry: *const SiftSegEntryC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f1_ct_ffi::core_lane::sift_rs_f1_lane_flag_chains(index, entry.cast(), false, err)
    }
}

#[inline]
pub(crate) unsafe fn r3_b_page_lsn(page: *const u8) -> u64 {
    let mut q = CpgCall::default();
    q.i[0] = 16;
    q.p[0] = page.cast_mut().cast();
    unsafe { b3_q(18, &mut q) }
}

pub(crate) unsafe fn r3_b_read_wbuf_page_try(
    index: *mut c_void,
    blk: u32,
    seg_gen: u64,
    page_copy: *mut u8,
    lsn_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 13;
    c.p[0] = index;
    c.p[1] = page_copy.cast();
    c.u[0] = u64::from(blk);
    c.u[1] = seg_gen;
    let st = unsafe { b3_op(123, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *lsn_out = c.u[2] };
    }
    st
}

pub(crate) unsafe fn r3_b_arena_get_try(out: *mut *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 2;
    c.u[0] = size_of::<ArenaC>() as u64;
    let st = unsafe { b3_op(127, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as usize as *mut c_void };
    }
    st
}

pub(crate) unsafe fn r3_b_arena_seg_map_try(
    idx: c_int,
    out: *mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 3;
    c.i[1] = i64::from(idx);
    c.u[0] = (ARENA_SEG_PAGES * ARENA_PAGE) as u64;
    let st = unsafe { b3_op(127, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as usize as *mut u8 };
    }
    st
}

pub(crate) unsafe fn r3_b_arena_seg_unmap(idx: c_int) {
    let name = format!("sift_col_wbuf_arena_4_seg{idx}\0");
    unsafe { sift_dsm_unmap(name.as_ptr().cast(), ARENA_SEG_PAGES * ARENA_PAGE) };
}

#[inline]
pub(crate) unsafe fn r3_b_arena_spin_acquire(a: *mut c_void) {
    unsafe { b3_spin(a, true) };
}

#[inline]
pub(crate) unsafe fn r3_b_arena_spin_release(a: *mut c_void) {
    unsafe { b3_spin(a, false) };
}

#[inline]
pub(crate) unsafe fn r3_b_arena_cv_prepare(a: *mut c_void) {
    let cv = unsafe { &raw mut (*a.cast::<ArenaC>()).rebuilt };
    unsafe { ConditionVariablePrepareToSleep(cv.cast()) };
}

pub(crate) unsafe fn r3_b_arena_cv_sleep_try(a: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 4;
    c.p[0] = a;
    unsafe { b3_op(127, &mut c, err) }
}

#[inline]
pub(crate) unsafe fn r3_b_arena_cv_cancel() {
    unsafe { ConditionVariableCancelSleep() };
}

#[inline]
pub(crate) unsafe fn r3_b_arena_cv_broadcast(a: *mut c_void) {
    let cv = unsafe { &raw mut (*a.cast::<ArenaC>()).rebuilt };
    unsafe { ConditionVariableBroadcast(cv.cast()) };
}

#[inline]
pub(crate) unsafe fn r3_b_arena_register_exit() {
    let mut q = CpgCall::default();
    q.i[0] = 20;
    unsafe { b3_q(18, &mut q) };
}

#[inline]
pub(crate) unsafe fn r3_b_my_proc_number() -> c_int {
    let mut env = CpgCall::default();
    unsafe { b2_q(19, &mut env) };
    env.i[1] as c_int
}

#[inline]
pub(crate) unsafe fn r3_b_my_database_id() -> u32 {
    let mut env = CpgCall::default();
    unsafe { b2_q(19, &mut env) as u32 }
}

#[inline]
pub(crate) unsafe fn r3_b_now_ts() -> i64 {
    unsafe { sift_cpg_now_ts() }
}

#[inline]
pub(crate) unsafe fn r3_b_stmt_start_ts() -> i64 {
    unsafe { GetCurrentStatementStartTimestamp() }
}

#[inline]
pub(crate) unsafe fn r3_b_ts_diff_exceeds(start: i64, stop: i64, ms: i64) -> bool {
    unsafe { TimestampDifferenceExceeds(start, stop, ms as i32) }
}

pub(crate) unsafe fn r3_b_shm_log_grow_refused() {
    let mut c = CpgCall::default();
    c.i[0] = 7;
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { b3_op(127, &mut c, &mut eb) };
}

pub(crate) unsafe fn r3_b_arena_slot_alive_try(
    indexoid: u32,
    relnum: u32,
    seg_gen: u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 5;
    c.u[0] = u64::from(indexoid);
    c.u[1] = u64::from(relnum);
    let st = unsafe { b3_op(127, &mut c, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let index = c.u[0] as usize as *mut c_void;
    if index.is_null() {
        unsafe { *out = false };
        return SiftStatus::Ok;
    }
    let (mut snap, mut segs, mut nsegs, mut ver, mut meta) = (
        ptr::null_mut(),
        ptr::null_mut(),
        0 as c_int,
        0u64,
        ptr::null_mut(),
    );
    let st = unsafe {
        sift_cpg_dir_read(
            index, &mut snap, &mut segs, &mut nsegs, &mut ver, &mut meta, err,
        )
    };
    let mut alive = false;
    if st == SiftStatus::Ok {
        for j in 0..(nsegs.max(0) as usize) {
            let e = unsafe { &*segs.add(j) };
            if e.seg_gen == seg_gen
                && (e.kind == SIFT_SEG_WBUF_OPEN || e.kind == SIFT_SEG_WBUF_SEALED)
            {
                alive = true;
            }
        }
        unsafe { sift_cpg_dir_free(snap) };
    }
    unsafe { sift_cpg_rel_close(index, ACCESS_SHARE_LOCK) };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe { *out = alive };
    SiftStatus::Ok
}

pub(crate) unsafe fn r3_b_db_exists_try(
    db: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 13;
    c.u[0] = u64::from(db);
    let st = unsafe { b3_op(95, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn r3_b_arena_gc_seal_try(indexoid: u32, err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 6;
    c.u[0] = u64::from(indexoid);
    unsafe { b3_op(127, &mut c, err) }
}

#[inline]
pub(crate) unsafe fn r3_b_written_ring_slot() -> u32 {
    let mut q = CpgCall::default();
    q.i[0] = 21;
    unsafe { b3_q(18, &mut q) as u32 }
}
