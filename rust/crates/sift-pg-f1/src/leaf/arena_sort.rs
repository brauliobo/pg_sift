use crate::col::pg_prim::{
    sift_cpg_dir_free, sift_cpg_mcxt_create, sift_cpg_palloc, sift_cpg_pfree, sift_cpg_rel_close,
};
use crate::core::SiftColBatchC;
use crate::core::batch::SiftColRowC;
use crate::lane::lane::{sift_lane_npages, sift_rs_f1_lane_blocks, sift_rs_f1_lane_verify};
use crate::leaf::helpers::{CpgDirRead, cpg_dir_read};
use crate::leaf::pg;
use crate::leaf::rollup_callbacks::b3_spin;
use crate::leaf::write_buffer_hooks::*;
use crate::table::col::api::SiftColSchema;
use crate::tomb::journal::sift_rs_f1_lane_bulkdelete;
use crate::wbuf::SiftSegEntryC;
use crate::wbuf::arena::{ARENA_PAGE, ARENA_SEG_PAGES, ArenaC, sift_rs_wbuf_arena_full};
use crate::wbuf::lookup::{
    sift_rs_wbuf_collect_rows, sift_rs_wbuf_flag_row, sift_rs_wbuf_verify_page,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::frame::pg_result;
pub(crate) unsafe fn tuplesort_begin_try(
    budget_kb: c_int,
    out: *mut *mut sift_abi::handles::Tuplesortstate,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe { pg::raw::tuplesort_begin_datum(i64::from(budget_kb), err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.cast() };
    }
    st
}
pub(crate) unsafe fn tuplesort_put_try(
    ts: *mut sift_abi::handles::Tuplesortstate,
    rec: *const u8,
    len: usize,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::sort_datum_put(len as u64, rec.cast_mut().cast(), ts.cast()) }
}
pub(crate) use pg::tuplesort_performsort as tuplesort_sort_try;
pub(crate) unsafe fn tuplesort_get_try(
    ts: *mut sift_abi::handles::Tuplesortstate,
    ptr_out: &mut *mut u8,
    len_out: &mut usize,
    got_out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe { pg::raw::tuplesort_getdatum(ts.cast(), err) };
    if st == SiftStatus::Ok {
        let got = c.0 != 0;
        unsafe { *got_out = got };
        if got {
            *ptr_out = c.1.cast();
            *len_out = c.2 as usize;
        }
    }
    st
}
pub(crate) unsafe fn tuplesort_rescan_try(
    ts: *mut sift_abi::handles::Tuplesortstate,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::tuplesort_rescan(ts.cast()) }
}
pub(crate) unsafe fn tuplesort_end_try(
    ts: *mut sift_abi::handles::Tuplesortstate,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::raw::tuplesort_end(ts.cast(), err).0 }
}
pub(crate) unsafe fn cbatch_create_try(
    cx: *mut HostMemCtx,
    schema: *const SiftColSchema,
    out: *mut *mut SiftColBatchC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (st, c) = pg::raw::cbatch_create(cx.cast(), schema.cast_mut().cast(), err);
        if st == SiftStatus::Ok {
            *out = c as *mut SiftColBatchC;
        }
        st
    }
}
pub(crate) unsafe fn cbatch_reset_try(
    b: *mut SiftColBatchC,
    sb: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::cbatch_reset(b.cast(), u64::from(sb)) }
}
pub(crate) unsafe fn cbatch_add_try(
    b: *mut SiftColBatchC,
    row: *const SiftColRowC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::raw::cbatch_add(b.cast(), row.cast_mut().cast(), err).0 }
}
pub(crate) unsafe fn cbatch_mark_dead_try(
    b: *mut SiftColBatchC,
    keys: *const u64,
    n: c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::cbatch_mark_dead(b.cast(), keys.cast_mut().cast(), i64::from(n)) }
}
pub(crate) unsafe fn cache_create_context_try(
    name: *const c_char,
    out: *mut *mut HostMemCtx,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (st, c) = pg::raw::cache_create_context(name.cast_mut().cast(), err);
        if st == SiftStatus::Ok {
            *out = c as *mut HostMemCtx;
        }
        st
    }
}
#[inline]
pub(crate) unsafe fn cache_register_lookup() {
    unsafe { pg::register_lookup() };
}
#[inline]
pub(crate) unsafe fn cache_register_sets() {
    unsafe { pg::register_sets() };
}
pub(crate) fn cache_commit_try(out: &mut bool, err: &mut SiftErrBuf) -> SiftStatus {
    let (st, c) = unsafe { pg::raw::cache_commit(err) };
    if st == SiftStatus::Ok {
        *out = c != 0;
    }
    st
}
pub(crate) unsafe fn allocset_cache_try(
    parent: *mut HostMemCtx,
    name: *const c_char,
    out: *mut *mut HostMemCtx,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_cpg_mcxt_create(parent, name, true, out, err) }
}
pub(crate) unsafe fn gen_context_create_try(
    _name: *const c_char,
) -> Result<*mut HostMemCtx, sift_host::SiftError> {
    let c = unsafe { pg::generation_context_create() }?;
    Ok(c as *mut HostMemCtx)
}
#[inline]
pub(crate) unsafe fn mcxt_mem_allocated(cx: *mut HostMemCtx) -> i64 {
    unsafe { MemoryContextMemAllocated(cx, true) as i64 }
}
unsafe extern "C" fn collect_rows_rs_cb(
    arg: *mut c_void,
    page: *mut c_void,
    offs: *mut usize,
    tids: *mut CItemPointerData,
) -> c_int {
    unsafe {
        let w = &*arg.cast::<PageWalkC>();
        let mut n = 0;
        pg_result(w.index, || {
            sift_rs_wbuf_collect_rows(w.index, w.hs, page.cast(), offs, tids, &mut n)
        });
        n
    }
}
unsafe extern "C" fn flag_row_rs_cb(page: *mut c_void, off: usize) {
    unsafe { sift_rs_wbuf_flag_row(page.cast(), off) };
}
unsafe extern "C" fn verify_page_rs_cb(arg: *mut c_void, page: *mut u8, blk: u32) {
    unsafe {
        let w = &*arg.cast::<PageWalkC>();
        pg_result(w.index, || {
            sift_rs_wbuf_verify_page(w.index, w.hs, w.schema, page, blk)
        });
    }
}
pub(crate) struct LaneBulkdeleteTryArgs<'a0> {
    pub(crate) index: *mut HostRel,
    pub(crate) entry: *const SiftSegEntryC,
    pub(crate) hs: usize,
    pub(crate) recsize0: usize,
    pub(crate) cb: unsafe extern "C" fn(*mut CItemPointerData, *mut c_void) -> bool,
    pub(crate) cbstate: *mut c_void,
    pub(crate) stats: *mut sift_abi::handles::SiftAggScanStats,
    pub(crate) out: *mut i64,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn lane_bulkdelete_try(
    LaneBulkdeleteTryArgs {
        index,
        entry,
        hs,
        recsize0,
        cb,
        cbstate,
        stats,
        out,
        err,
    }: LaneBulkdeleteTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        let mut page = ptr::null_mut();
        crate::try_status!(sift_cpg_palloc(
            ptr::null_mut(),
            BLCKSZ,
            false,
            &mut page,
            err
        ));
        let mut w = PageWalkC {
            index,
            hs,
            schema: ptr::null(),
        };
        let mut live = 0;
        let st = sift_rs_f1_lane_bulkdelete(crate::tomb::journal::SiftRsF1LaneBulkdeleteArgs {
            index,
            entry: entry.cast(),
            hdrsize: hs,
            minrec: recsize0,
            scratch: page.cast(),
            collect: collect_rows_rs_cb,
            flag: flag_row_rs_cb,
            arg: (&raw mut w).cast(),
            cb,
            cbstate,
            live_out: &mut live,
            removed_out: out,
            err,
        });
        sift_cpg_pfree(page);
        if st == SiftStatus::Ok {
            crate::store::shims::sift_f1lt_stats_add(stats, live, *out);
        }
        st
    }
}
pub(crate) unsafe fn lane_extents_try(
    index: *mut HostRel,
    entry: *const SiftSegEntryC,
    n: &mut c_int,
    out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (mut blks, mut nb) = (ptr::null_mut(), 0);
        crate::try_status!(sift_rs_f1_lane_blocks(
            index,
            entry.cast(),
            &mut nb,
            &mut blks,
            err
        ));
        let (mut ne, mut exts) = (0, ptr::null_mut());
        let st = crate::guard::run_ffi(err, || {
            crate::lane::lane::sift_rs_f1_blocks_to_extents(
                blks,
                nb,
                (*entry.cast::<crate::store::types::CSiftSegEntry>()).header_blk,
                &mut ne,
                &mut exts,
            )
        });
        if st == SiftStatus::Ok {
            *n = ne;
            *out = exts.cast();
        }
        st
    }
}
pub(crate) unsafe fn lane_npages_try(
    index: *mut HostRel,
    entry: *const SiftSegEntryC,
    out: *mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut hdr = core::mem::zeroed();
        let st = crate::lane::ops::lane_read_header_rs(index, &*entry.cast(), &mut hdr, err);
        if st == SiftStatus::Ok {
            *out = u64::from(sift_lane_npages(&hdr));
        }
        st
    }
}
pub(crate) unsafe fn lane_verify_try(
    index: *mut HostRel,
    entry: *const SiftSegEntryC,
    hs: usize,
    schema: *const SiftColSchema,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut w = PageWalkC { index, hs, schema };
    unsafe {
        crate::guard::run_ffi(err, || {
            sift_rs_f1_lane_verify(
                index,
                entry.cast(),
                hs,
                (verify_page_rs_cb as *const u8).cast(),
                (&raw mut w).cast(),
            )
        })
    }
}
pub(crate) fn relid_by_filenumber_try(spc: u32, relnum: u32) -> Result<u32, sift_host::SiftError> {
    let c = unsafe { pg::relid_by_number(u64::from(spc), u64::from(relnum)) }?;
    Ok(c as u32)
}
pub(crate) fn reloid_exists_try(oid: u32) -> Result<bool, sift_host::SiftError> {
    let c = unsafe { pg::search_sys_cache_exists1(u64::from(oid)) }?;
    Ok(c != 0)
}
pub(crate) unsafe fn pend_check_slots_try(
    index: *mut HostRel,
    rows: *const u8,
    total: usize,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::check_pending_slots(index.cast(), rows.cast_mut().cast(), total as u64) }
}
pub(crate) unsafe fn seal_limit_try(
    index: *mut HostRel,
    limit_pages: u32,
    out: *mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let CpgDirRead {
            snap, segs, nsegs, ..
        } = match cpg_dir_read(index, err) {
            Ok(d) => d,
            Err(st) => return st,
        };
        let mut limit = limit_pages;
        let mut res = SiftStatus::Ok;
        for e in sift_pg_base::guard::opt_slice(segs, nsegs.max(0) as usize) {
            if e.kind == SIFT_SEG_WBUF_OPEN {
                let mut full = false;
                res = crate::guard::run_ffi(err, || {
                    sift_rs_wbuf_arena_full(index, e.seg_gen, (limit as usize) * BLCKSZ, &mut full)
                });
                if res != SiftStatus::Ok {
                    break;
                }
                if full {
                    limit = 0;
                }
            }
        }
        sift_cpg_dir_free(snap);
        if res == SiftStatus::Ok {
            *out = limit;
        }
        res
    }
}
pub(crate) struct LaneSealTryArgs<'a0> {
    pub(crate) index: *mut HostRel,
    pub(crate) force: bool,
    pub(crate) hs: usize,
    pub(crate) format: u16,
    pub(crate) limit: u32,
    pub(crate) quarter: bool,
    pub(crate) out: *mut u64,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn lane_seal_try(
    LaneSealTryArgs {
        index,
        force,
        hs,
        format,
        limit,
        quarter,
        out,
        err,
    }: LaneSealTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        let (st, c) = pg::raw::lane_seal(
            index.cast(),
            force,
            hs as u64,
            u64::from(format),
            u64::from(limit),
            quarter,
            err,
        );
        if st == SiftStatus::Ok {
            *out = c;
        }
        st
    }
}
pub(crate) unsafe fn lane_rotate_try(
    index: *mut HostRel,
    hs: usize,
    format: u16,
    out: *mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (st, c) = pg::raw::lane_rotate(index.cast(), hs as u64, u64::from(format), err);
        if st == SiftStatus::Ok {
            *out = c;
        }
        st
    }
}
pub(crate) unsafe fn lane_flag_sealed_try(
    index: *mut HostRel,
    entry: *const SiftSegEntryC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::lane::lane::sift_rs_f1_lane_flag_chains(index, entry.cast(), false, err) }
}
#[inline]
pub(crate) unsafe fn page_lsn(page: *const u8) -> u64 {
    unsafe { pg::page_get_lsn(page.cast_mut().cast()) }
}
pub(crate) unsafe fn read_wbuf_page_try(
    index: *mut HostRel,
    blk: u32,
    seg_gen: u64,
    page_copy: *mut u8,
) -> Result<u64, sift_host::SiftError> {
    let c =
        unsafe { pg::lane_read_locked(index.cast(), u64::from(blk), seg_gen, page_copy.cast()) }?;
    Ok(c)
}
pub(crate) fn arena_get_try() -> Result<*mut c_void, sift_host::SiftError> {
    let c = unsafe { pg::arena_open(size_of::<ArenaC>() as u64) }?;
    Ok(c)
}
pub(crate) fn arena_seg_map_try(idx: c_int) -> Result<*mut u8, sift_host::SiftError> {
    let c = unsafe { pg::arena_segment(i64::from(idx), (ARENA_SEG_PAGES * ARENA_PAGE) as u64) }?;
    Ok(c as usize as *mut u8)
}
pub(crate) fn arena_seg_unmap(idx: c_int) {
    let name = format!("sift_col_wbuf_arena_4_seg{idx}\0");
    unsafe { sift_dsm_unmap(name.as_ptr().cast(), ARENA_SEG_PAGES * ARENA_PAGE) };
}
#[inline]
pub(crate) unsafe fn arena_spin_acquire(a: *mut c_void) {
    unsafe { b3_spin(a, true) };
}
#[inline]
pub(crate) unsafe fn arena_spin_release(a: *mut c_void) {
    unsafe { b3_spin(a, false) };
}
#[inline]
pub(crate) unsafe fn arena_cv_prepare(a: *mut ArenaC) {
    let cv = unsafe { &raw mut (*a.cast::<ArenaC>()).rebuilt };
    unsafe { ConditionVariablePrepareToSleep(cv.cast()) };
}
pub(crate) unsafe fn arena_cv_sleep_try(a: *mut c_void, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { pg::raw::arena_sleep(a.cast(), err).0 }
}
#[inline]
pub(crate) unsafe fn arena_cv_broadcast(a: *mut ArenaC) {
    let cv = unsafe { &raw mut (*a.cast::<ArenaC>()).rebuilt };
    unsafe { ConditionVariableBroadcast(cv.cast()) };
}
#[inline]
pub(crate) fn arena_register_exit() {
    unsafe { pg::reader_shm_register_before_exit() };
}
#[inline]
pub(crate) fn my_proc_number() -> c_int {
    let env = unsafe { pg::worker_env() };
    env.2 as c_int
}
#[inline]
pub(crate) fn my_database_id() -> u32 {
    unsafe { pg::worker_env().0 as u32 }
}
#[inline]
pub(crate) fn ts_diff_exceeds(start: i64, stop: i64, ms: i64) -> bool {
    unsafe { TimestampDifferenceExceeds(start, stop, ms as i32) }
}
pub(crate) fn shm_log_grow_refused() {
    let mut eb = SiftErrBuf::default();
    let _ = unsafe { pg::raw::arena_failure(&mut eb).0 };
}
pub(crate) unsafe fn arena_slot_alive_try(
    indexoid: u32,
    relnum: u32,
    seg_gen: u64,
    out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe { pg::raw::arena_relation(u64::from(indexoid), u64::from(relnum), err) };
    sift_pg_base::try_status!(st);
    let index = core::ptr::with_exposed_provenance_mut::<c_void>(c as usize);
    if index.is_null() {
        {
            *out = false
        };
        return SiftStatus::Ok;
    }
    let CpgDirRead {
        snap, segs, nsegs, ..
    } = match unsafe { cpg_dir_read(index.cast(), err) } {
        Ok(d) => d,
        Err(st) => {
            unsafe { sift_cpg_rel_close(index.cast(), ACCESS_SHARE_LOCK) };
            return st;
        }
    };
    let mut alive = false;
    for e in unsafe { sift_pg_base::guard::opt_slice(segs, nsegs.max(0) as usize) } {
        if e.seg_gen == seg_gen && (e.kind == SIFT_SEG_WBUF_OPEN || e.kind == SIFT_SEG_WBUF_SEALED)
        {
            alive = true;
        }
    }
    unsafe {
        sift_cpg_dir_free(snap);
        sift_cpg_rel_close(index.cast(), ACCESS_SHARE_LOCK);
        *out = alive;
    }
    SiftStatus::Ok
}
pub(crate) unsafe fn db_exists_try(db: u32, out: &mut bool, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let (st, c) = pg::raw::reader_search_sys_cache_exists1(u64::from(db), err);
        if st == SiftStatus::Ok {
            *out = c != 0;
        }
        st
    }
}
pub(crate) fn arena_gc_seal_try(indexoid: u32) -> Result<(), sift_host::SiftError> {
    unsafe { pg::arena_try_open(u64::from(indexoid)) }
}
#[inline]
pub(crate) fn written_ring_slot() -> u32 {
    unsafe { pg::ring_slot() as u32 }
}
