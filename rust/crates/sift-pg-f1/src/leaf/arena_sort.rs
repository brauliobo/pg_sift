//! Rust orchestration for Format 1 write-buffer PG hooks (`r3_b_*`, replacing `f1_pg_wbuf.c`).

use crate::leaf::helpers::{CpgDirRead, cpg_dir_read};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::col::pg_prim::{
    CpgCall, sift_cpg_dir_free, sift_cpg_mcxt_create, sift_cpg_now_ts, sift_cpg_palloc,
    sift_cpg_pfree, sift_cpg_rel_close,
};
use crate::core::SiftColBatchC;
use crate::core::batch::SiftColRowC;
use crate::lane::lane::{sift_lane_npages, sift_rs_f1_lane_blocks, sift_rs_f1_lane_verify};
use crate::leaf::maintenance_callbacks::{b2_op, b2_q};
use crate::leaf::rollup_callbacks::{b3_op, b3_q, b3_spin};
use crate::table::col::api::SiftColSchema;
use crate::tomb::journal::sift_rs_f1_lane_bulkdelete;
use crate::wbuf::SiftSegEntryC;
use crate::wbuf::arena::{ARENA_PAGE, ARENA_SEG_PAGES, ArenaC, sift_rs_wbuf_arena_full};
use crate::wbuf::lookup::{
    sift_rs_wbuf_collect_rows, sift_rs_wbuf_flag_row, sift_rs_wbuf_verify_page,
};

use crate::leaf::write_buffer_hooks::*;

pub(crate) unsafe fn r3_b_tuplesort_begin_try(
    budget_kb: c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 0).i(1, i64::from(budget_kb));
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
) -> Result<(), sift_host::SiftError> {
    crate::f1_cpg_op!(@rust b3_op, 125,
        i[0] = 1,
        p[0] = ts,
        p[1] = rec.cast_mut().cast(),
        u[0] = len as u64
    )
    .map(|_| ())
}

pub(crate) unsafe fn r3_b_tuplesort_sort_try(ts: *mut c_void) -> Result<(), sift_host::SiftError> {
    crate::f1_cpg_op!(@rust b3_op, 125, i[0] = 2, p[0] = ts).map(|_| ())
}

pub(crate) unsafe fn r3_b_tuplesort_get_try(
    ts: *mut c_void,
    ptr_out: *mut *mut u8,
    len_out: *mut usize,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 3).p(0, ts);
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
) -> Result<(), sift_host::SiftError> {
    crate::f1_cpg_op!(@rust b3_op, 125, i[0] = 4, p[0] = ts).map(|_| ())
}

pub(crate) unsafe fn r3_b_tuplesort_end_try(ts: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 5).p(0, ts);
    unsafe { b3_op(125, &mut c, err) }
}

pub(crate) unsafe fn r3_b_cbatch_create_try(
    cx: *mut HostMemCtx,
    schema: *const SiftColSchema,
    out: *mut *mut SiftColBatchC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 0)
        .p(0, cx.cast())
        .p(1, schema.cast_mut().cast());
    let st = unsafe { b3_op(126, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as usize as *mut SiftColBatchC };
    }
    st
}

pub(crate) unsafe fn r3_b_cbatch_reset_try(
    b: *mut SiftColBatchC,
    sb: u32,
) -> Result<(), sift_host::SiftError> {
    crate::f1_cpg_op!(@rust b3_op, 126, i[0] = 1, p[0] = b.cast(), u[0] = u64::from(sb)).map(|_| ())
}

pub(crate) unsafe fn r3_b_cbatch_add_try(
    b: *mut SiftColBatchC,
    row: *const SiftColRowC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 2)
        .p(0, b.cast())
        .p(1, row.cast_mut().cast());
    unsafe { b3_op(126, &mut c, err) }
}

pub(crate) unsafe fn r3_b_cbatch_mark_dead_try(
    b: *mut SiftColBatchC,
    keys: *const u64,
    n: c_int,
) -> Result<(), sift_host::SiftError> {
    crate::f1_cpg_op!(@rust b3_op, 126,
        i[0] = 3,
        p[0] = b.cast(),
        p[1] = keys.cast_mut().cast(),
        i[1] = i64::from(n)
    )
    .map(|_| ())
}

pub(crate) unsafe fn r3_b_cache_create_context_try(
    name: *const c_char,
    out: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 12).p(0, name.cast_mut().cast());
    let st = unsafe { b3_op(95, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as usize as *mut HostMemCtx };
    }
    st
}

#[inline]
pub(crate) unsafe extern "C" fn r3_b_cache_register_lookup() {
    let mut q = CpgCall::default().i(0, 16).i(1, 1);
    unsafe { b3_q(17, &mut q) };
}

#[inline]
pub(crate) unsafe extern "C" fn r3_b_cache_register_sets() {
    let mut q = CpgCall::default().i(0, 16).i(1, 2);
    unsafe { b3_q(17, &mut q) };
}

pub(crate) unsafe fn r3_b_cache_commit_try(out: *mut bool, err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 5);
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
) -> Result<*mut HostMemCtx, sift_host::SiftError> {
    let c = crate::f1_cpg_op!(@rust b3_op, 126, i[0] = 7)?;
    Ok(c.u[0] as usize as *mut HostMemCtx)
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
    let mut n = 0;
    unsafe {
        sift_pg_base::pg::frame::pg_rs_call(w.index, |eb| {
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
        sift_pg_base::pg::frame::pg_rs_call(w.index, |eb| {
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
    crate::try_status!(unsafe { sift_cpg_palloc(ptr::null_mut(), BLCKSZ, false, &mut page, err) });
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
    let mut nb = 0;
    crate::try_status!(unsafe {
        sift_rs_f1_lane_blocks(index, entry.cast(), &mut nb, &mut blks, err)
    });
    // `sift_lane_extents` compresses sorted blocks into extents via `sift_rs_extents_of_blocks`
    let mut ne = 0;
    let mut exts = ptr::null_mut();
    let st = unsafe {
        crate::lane::lane::sift_rs_f1_blocks_to_extents(
            blks,
            nb,
            (*entry.cast::<crate::store::types::CSiftSegEntry>()).header_blk,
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
    let st = unsafe { crate::lane::ops::lane_read_header_rs(index, &*entry.cast(), &mut hdr, err) };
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
) -> Result<u32, sift_host::SiftError> {
    let c = crate::f1_cpg_op!(@rust b3_op, 127, i[0] = 0, u[0] = u64::from(spc), u[1] = u64::from(relnum))?;
    Ok(c.u[0] as u32)
}

pub(crate) unsafe fn r3_b_reloid_exists_try(oid: u32) -> Result<bool, sift_host::SiftError> {
    let c = crate::f1_cpg_op!(@rust b2_op, 147, u[0] = u64::from(oid))?;
    Ok(c.u[0] != 0)
}

pub(crate) unsafe fn r3_b_pend_check_slots_try(
    index: *mut c_void,
    rows: *const u8,
    total: usize,
) -> Result<(), sift_host::SiftError> {
    crate::f1_cpg_op!(@rust b3_op, 126,
        i[0] = 9,
        p[0] = index,
        p[1] = rows.cast_mut().cast(),
        u[0] = total as u64
    )
    .map(|_| ())
}

pub(crate) unsafe fn r3_b_seal_limit_try(
    index: *mut c_void,
    limit_pages: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let CpgDirRead {
        snap, segs, nsegs, ..
    } = match unsafe { cpg_dir_read(index, err) } {
        Ok(d) => d,
        Err(st) => return st,
    };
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
    let mut c = CpgCall::default()
        .i(0, 10)
        .p(0, index)
        .b(0, force)
        .b(1, quarter)
        .u(0, hs as u64)
        .u(1, u64::from(format))
        .u(2, u64::from(limit));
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
    let mut c = CpgCall::default()
        .i(0, 11)
        .p(0, index)
        .u(0, hs as u64)
        .u(1, u64::from(format));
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
    unsafe { crate::lane::lane::sift_rs_f1_lane_flag_chains(index, entry.cast(), false, err) }
}

#[inline]
pub(crate) unsafe fn r3_b_page_lsn(page: *const u8) -> u64 {
    let mut q = CpgCall::default().i(0, 16).p(0, page.cast_mut().cast());
    unsafe { b3_q(18, &mut q) }
}

pub(crate) unsafe fn r3_b_read_wbuf_page_try(
    index: *mut c_void,
    blk: u32,
    seg_gen: u64,
    page_copy: *mut u8,
) -> Result<u64, sift_host::SiftError> {
    let c = crate::f1_cpg_op!(@rust b3_op, 123,
        i[0] = 13,
        p[0] = index,
        p[1] = page_copy.cast(),
        u[0] = u64::from(blk),
        u[1] = seg_gen)?;
    Ok(c.u[2])
}

pub(crate) unsafe fn r3_b_arena_get_try() -> Result<*mut c_void, sift_host::SiftError> {
    let c = crate::f1_cpg_op!(@rust b3_op, 127, i[0] = 2, u[0] = size_of::<ArenaC>() as u64)?;
    Ok(c.u[0] as usize as *mut c_void)
}

pub(crate) unsafe fn r3_b_arena_seg_map_try(idx: c_int) -> Result<*mut u8, sift_host::SiftError> {
    let c = crate::f1_cpg_op!(@rust b3_op, 127,
        i[0] = 3,
        i[1] = i64::from(idx),
        u[0] = (ARENA_SEG_PAGES * ARENA_PAGE) as u64)?;
    Ok(c.u[0] as usize as *mut u8)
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
    let mut c = CpgCall::default().i(0, 4).p(0, a);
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
    let mut q = CpgCall::default().i(0, 20);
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
    let mut c = CpgCall::default().i(0, 7);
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
    let mut c = CpgCall::default()
        .i(0, 5)
        .u(0, u64::from(indexoid))
        .u(1, u64::from(relnum));
    let st = unsafe { b3_op(127, &mut c, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let index = c.u[0] as usize as *mut c_void;
    if index.is_null() {
        unsafe { *out = false };
        return SiftStatus::Ok;
    }
    let CpgDirRead {
        snap, segs, nsegs, ..
    } = match unsafe { cpg_dir_read(index, err) } {
        Ok(d) => d,
        Err(st) => {
            unsafe { sift_cpg_rel_close(index, ACCESS_SHARE_LOCK) };
            return st;
        }
    };
    let mut alive = false;
    for j in 0..(nsegs.max(0) as usize) {
        let e = unsafe { &*segs.add(j) };
        if e.seg_gen == seg_gen && (e.kind == SIFT_SEG_WBUF_OPEN || e.kind == SIFT_SEG_WBUF_SEALED)
        {
            alive = true;
        }
    }
    unsafe { sift_cpg_dir_free(snap) };
    unsafe { sift_cpg_rel_close(index, ACCESS_SHARE_LOCK) };
    unsafe { *out = alive };
    SiftStatus::Ok
}

pub(crate) unsafe fn r3_b_db_exists_try(
    db: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 13).u(0, u64::from(db));
    let st = unsafe { b3_op(95, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn r3_b_arena_gc_seal_try(indexoid: u32) -> Result<(), sift_host::SiftError> {
    crate::f1_cpg_op!(@rust b3_op, 127, i[0] = 6, u[0] = u64::from(indexoid)).map(|_| ())
}

#[inline]
pub(crate) unsafe fn r3_b_written_ring_slot() -> u32 {
    let mut q = CpgCall::default().i(0, 21);
    unsafe { b3_q(18, &mut q) as u32 }
}
