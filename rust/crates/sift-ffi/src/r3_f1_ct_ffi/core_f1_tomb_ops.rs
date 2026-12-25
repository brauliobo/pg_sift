//! Format 1 tombstone WAL writes, pair-journal directory append, header/page
//! reads, and rewrite helpers, replacing `core_f1_lane_tomb_ext_pg.c` and
//! `core_f1_lane_tomb_ext2_pg.c`.

pub(super) mod prelude {
    #![allow(unused_imports)]
    pub(crate) use core::ffi::{CStr, c_char, c_int, c_void};
    pub(crate) use core::mem::size_of;
    pub(crate) use core::ptr;
    pub(crate) use core::sync::atomic::{AtomicU32, AtomicU64 as A64, Ordering as AOrd};
    #[cfg(feature = "testing")]
    pub(crate) use core::sync::atomic::{AtomicU64, Ordering};

    pub(crate) use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
    pub(crate) use sift_abi::{SiftErrBuf, SiftStatus};
    pub(crate) use sift_f1_store::dir_substrate::wire::{SIFT_FORMAT_MAJOR, SIFT_MAGIC};
    pub(crate) use sift_maint::tomb_ops::SIFT_TOMB_CAP;

    pub(crate) use crate::c_host::{sift_host_alloc, sift_host_free};
    pub(crate) use crate::f1_tbl_dml_ffi::f1_tomb_dv::sift_dv_slots_of;
    pub(crate) use crate::r3_core_ffi::pg_rs_call;
    pub(crate) use crate::r3_core_ffi::sortruns::{
        sift_rs_r3_srun_add, sift_rs_r3_srun_cur_chunk, sift_rs_r3_srun_cur_init,
        sift_rs_r3_srun_cur_peek, sift_rs_r3_srun_range, sift_srun_cur_next, sift_srun_cur_seek,
        sift_srun_init,
    };
    pub(crate) use crate::r3_f1_ct_ffi::core_f1_lane_ops::{
        CSiftLanePageHead, lane_grow_rs, lane_hdr_ptr, lane_head_ptr, lane_lock_tail_rs,
        lane_read_header_rs, lane_read_locked_rs,
    };
    pub(crate) use crate::r3_f1_ct_ffi::core_f1_store_ops::{
        CSiftDirChange, CSiftDirSnapshot, dir_reload_rs, dir_update_rs, meta_update_rs,
    };
    pub(crate) use crate::r3_f1_ct_ffi::core_freelist_ops::sift_rs_f1_alloc_page;
    pub(crate) use crate::r3_f1_ct_ffi::core_lane::{
        CSiftLaneData, CSiftWbufHeaderData, sift_lane_init_header, sift_lane_init_page,
    };
    pub(crate) use crate::r3_f1_ct_ffi::core_store::sift_rs_f1_store_new_gen;
    pub(crate) use crate::r3_f1_ct_ffi::core_tomb::{CSiftTomb, sift_rs_f1_tomb_fit_whole};
    pub(crate) use crate::r3_f1_ct_ffi::core_tomb_abi::{
        CHotLink, CSiftTombKeys, CSiftTombLog, CSiftTombPageRead, CTombHdrInfo, CTombSortRunCur,
        CTombSortRunSet,
    };
    pub(crate) use crate::r3_f1_ct_ffi::core_tomb_journal::{
        CPjdirPageSnapshot, sift_rs_f1_jdir_validate,
    };
    pub(crate) use crate::r3_f1_ct_ffi::core_tomb_runtime::sift_tomb_find_seg;
    pub(crate) use crate::r3_f1_ct_ffi::core_tomb_write::{
        CPairJournalPageSummaryV1, CRewriteState, CSiftTombChan, TombKeepDvFn, TombKeepFn,
        sift_rs_f1_tomb_chan_same, tomb_journal_make_summary,
    };
    pub(crate) use crate::r3_f1_ct_ffi::f1_host::{
        CSiftXlog, PG_BUF_EXCL, PG_BUF_SHARE, SIFT_METAPAGE_BLKNO, SIFT_PT_WBUFDATA,
        SIFT_PT_WBUFHEADER, SIFT_TOMB_LOCK_BLKNO, SIFT_WBUFPAGE_PJDIR, SiftF1PgArgs,
        UnlockReleaseBuffer, buf_page_info, check_page_rs, lock_page, page_set_used, pg_op,
        pg_query, raise_damage_data, read_buf_op, read_next_xid, rel_name_string, rel_nblocks,
        unlock_page, visit_phase, xlog_finish, xlog_register, xlog_start,
    };
    pub(crate) use crate::r3_f1_ct_ffi::{CSiftExtent, CSiftSegEntry, SIFT_PAGE_DATA_OFFSET};
}
#[allow(unused_imports)]
use self::prelude::*;

#[allow(unused_imports)]
pub(super) use super::core_f1_tomb_ext_abi::{set_tomb_fmt_cb, size_of_page_edit};
#[allow(unused_imports)]
pub(crate) use super::core_f1_tomb_ext_abi::{
    sift_tomb_append, sift_tomb_append_many, sift_tomb_edit, sift_tomb_entries, sift_tomb_init,
    sift_tomb_new_segment, sift_tomb_peek_keys, sift_tomb_prepare_update, sift_tomb_release_update,
    sift_tomb_set_chan, sift_tomb_set_format, sift_tomb_set_keys, tomb_journal_dir_append,
    tomb_journal_dir_init_page, tomb_read_page, tomb_table_count,
};
#[allow(unused_imports)]
pub(crate) use super::core_f1_tomb_rewrite::{
    f1tw_prepare_dv2_rs, f1tw_rewrite_alloc_hdr_rs, f1tw_rewrite_drain_and_publish_rs,
    f1tw_rewrite_finish_hdr_rs, f1tw_rewrite_flush_page_rs, f1tw_rewrite_keep_rs,
};
#[allow(unused_imports)]
pub(super) use super::core_f1_tomb_rewrite::{
    swap_tomb_cb, tomb_append_seg_rs, tomb_jdir_append_rs, tomb_lock_seg_rs, tomb_prep_rs,
};

pub(super) const SIFT_TOMB_DIR_LANE: usize = 1;
pub(super) const SIFT_TOMB_MAGIC: u32 = 0x544F_4D42;
pub(super) const SIFT_TOMB_PAGE_INIT: usize = 8;
pub(super) const SIFT_TOMB_HDR_OFF: usize = 104;
pub(super) const SIFT_TOMB_HDR_SIZE: usize = 48;
pub(super) const SIFT_TOMB_HDR_NOKEYS: usize = 32;
pub(super) const SIFT_TBL_SEG_TOMB: u16 = 0x0200;
pub(super) const SIFT_PJDIR_MAGIC: u32 = 0x504A_4431;
pub(super) const SIFT_PJDIR_V2_MAGIC: u32 = 0x504A_4432;
pub(super) const SIFT_PJDIR_VERSION: u16 = 1;
pub(super) const SIFT_PJDIR_V2_VERSION: u16 = 2;
pub(super) const SIFT_FORMAT_MINOR_PJDIR_CRC: u16 = 11;
pub(super) use sift_abi::format::SIFT_F2_FMT_2_4;
pub(super) const SIFT_TOMB_JOURNAL_FIRST: u16 = 3;

#[cfg(feature = "testing")]
pub(crate) static J_PAGES_READ: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "testing")]
pub(crate) static J_RECORDS_READ: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "testing")]
pub(crate) static J_PAGES_SKIPPED: AtomicU64 = AtomicU64::new(0);

#[inline]
pub(crate) fn f1lt_journal_test_note(pages_read: u64, records_read: u64, pages_skipped: u64) {
    #[cfg(feature = "testing")]
    {
        J_PAGES_READ.fetch_add(pages_read, Ordering::Relaxed);
        J_RECORDS_READ.fetch_add(records_read, Ordering::Relaxed);
        J_PAGES_SKIPPED.fetch_add(pages_skipped, Ordering::Relaxed);
    }
    #[cfg(not(feature = "testing"))]
    {
        let _ = (pages_read, records_read, pages_skipped);
    }
}

/// C-ABI `SiftTombHdr` (48 bytes, `src/core/f1/tomb/tomb.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(super) struct CSiftTombHdr {
    pub(super) magic: u32,
    pub(super) _pad: u32,
    pub(super) nentries: u64,
    pub(super) chan: CSiftTombChan,
    pub(super) keys: CSiftTombKeys,
}
pub(super) const _: () = assert!(size_of::<CSiftTombHdr>() == SIFT_TOMB_HDR_SIZE);

/// C-ABI `SiftTombPage` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(super) struct CSiftTombPage {
    pub(super) next: u32,
    pub(super) nent: u32,
}

/// C-ABI `SiftTombAppend` (12 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTombAppend {
    pub head: i32,
    pub tail: i32,
    pub count: c_int,
}
pub(super) const _: () = assert!(size_of::<CSiftTombAppend>() == 12);

/// C-ABI `SiftPairJrnlDirPage` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(super) struct CSiftPairJrnlDirPage {
    pub(super) head: CSiftLanePageHead,
    pub(super) magic: u32,
    pub(super) version: u16,
    pub(super) reserved: u16,
}

#[repr(C)]
pub(super) struct JournalPageSlot {
    pub(super) generation: u64,
    pub(super) sum: CPairJournalPageSummaryV1,
}

#[repr(C)]
pub(super) struct SiftJournalPages {
    pub(super) generation: u64,
    pub(super) synced_published: u64,
    pub(super) dir_blk: u32,
    pub(super) dir_pos: u16,
    pub(super) _pad: u16,
    pub(super) page: [JournalPageSlot; 512],
}

#[repr(C)]
pub(super) struct MinorArg {
    pub(super) target: u16,
    pub(super) changed: bool,
}

#[repr(C)]
pub(super) struct TombSwap {
    pub(super) old_gen: u64,
    pub(super) fresh: CSiftSegEntry,
}

#[inline]
pub(super) unsafe fn tomb_hdr_ptr(page: *mut u8) -> *mut CSiftTombHdr {
    // SAFETY: `SIFT_TOMB_HDR(page)` is at `SIFT_PAGE_DATA_OFFSET + 104`.
    unsafe { page.add(SIFT_PAGE_DATA_OFFSET + SIFT_TOMB_HDR_OFF).cast() }
}

#[inline]
pub(super) unsafe fn tomb_page_ptr(page: *mut u8) -> *mut CSiftTombPage {
    // SAFETY: `SIFT_TOMB_PAGE(page)` is at `SIFT_PAGE_DATA_OFFSET`.
    unsafe { page.add(SIFT_PAGE_DATA_OFFSET).cast() }
}

#[inline]
pub(super) unsafe fn tomb_ents_ptr(page: *mut u8) -> *mut CSiftTomb {
    // SAFETY: `SIFT_TOMB_ENTS(page)` is at `SIFT_PAGE_DATA_OFFSET + SIFT_TOMB_PAGE_INIT`.
    unsafe { page.add(SIFT_PAGE_DATA_OFFSET + SIFT_TOMB_PAGE_INIT).cast() }
}

#[inline]
pub(super) unsafe fn pjdir_page_ptr(page: *mut u8) -> *mut CSiftPairJrnlDirPage {
    // SAFETY: `SIFT_PJDIR_PAGE(page)` is at `SIFT_PAGE_DATA_OFFSET`.
    unsafe { page.add(SIFT_PAGE_DATA_OFFSET).cast() }
}

pub(super) fn pjdir_query(page: *mut u8) -> (bool, bool, u16) {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 21;
    a.p[0] = page.cast();
    pg_query(7, &mut a);
    (a.b[0], a.b[1], a.n[1] as u16)
}

pub(super) fn pjdir_seal(page: *mut u8) {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 22;
    a.p[0] = page.cast();
    pg_query(7, &mut a);
}

pub(super) fn pjdir_geom(v2: bool) -> (usize, u16) {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 23;
    a.b[0] = v2;
    pg_query(7, &mut a);
    (a.n[1] as usize, a.n[2] as u16)
}

#[inline]
pub(super) unsafe fn pjdir_ents_ptr(page: *mut u8, v2: bool) -> *mut CPairJournalPageSummaryV1 {
    let (init_b, _) = pjdir_geom(v2);
    // SAFETY: entries start immediately after `sift_pjdir_init_bytes(v2)`.
    unsafe { page.add(SIFT_PAGE_DATA_OFFSET + init_b).cast() }
}

pub(crate) fn tomb_corrupt_rs(rel: *mut c_void, detail: &str, err: *mut SiftErrBuf) -> SiftStatus {
    let rname = rel_name_string(rel);
    let msg = format!("relation \"{rname}\" has a corrupted tombstone log");
    raise_damage_data(rel, &msg, Some(detail), err)
}

pub(crate) fn f1lt_tomb_corrupt_cstr(
    rel: *mut c_void,
    detail: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides a valid NUL-terminated C string.
    let d = if detail.is_null() {
        ""
    } else {
        unsafe { CStr::from_ptr(detail) }.to_str().unwrap_or("")
    };
    tomb_corrupt_rs(rel, d, err)
}

pub(super) fn store_meta_minor_rs(
    idx: *mut c_void,
    out: &mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut nblks = 0u32;
    crate::r3_core_ffi::st_try!(rel_nblocks(idx, &mut nblks, err));
    if nblks == 0 {
        *out = 0;
        return SiftStatus::Ok;
    }
    let mut b = INVALID_BUFFER;
    let mut p = ptr::null_mut();
    crate::r3_core_ffi::st_try!(lane_read_locked_rs(
        idx,
        SIFT_METAPAGE_BLKNO,
        PG_BUF_SHARE as i32,
        &mut b,
        &mut p,
        err,
    ));
    // SAFETY: `p` is a locked metapage.
    unsafe {
        let d = p.add(SIFT_PAGE_DATA_OFFSET);
        let magic = ptr::read_unaligned(d.cast::<u32>());
        let major = ptr::read_unaligned(d.add(4).cast::<u16>());
        let minor = ptr::read_unaligned(d.add(6).cast::<u16>());
        *out = if magic == SIFT_MAGIC && major == SIFT_FORMAT_MAJOR {
            minor
        } else {
            0
        };
        UnlockReleaseBuffer(b);
    }
    SiftStatus::Ok
}

pub(super) unsafe extern "C" fn stamp_minor_cb(m: *mut c_void, a: *mut c_void) -> bool {
    // SAFETY: `m` is `SiftMetaPageData` (minor at offset 6), `a` is `MinorArg`.
    unsafe {
        let ma = &mut *(a.cast::<MinorArg>());
        let mp = m.cast::<u8>().add(6).cast::<u16>();
        let cur = ptr::read_unaligned(mp);
        if cur >= ma.target {
            return false;
        }
        ptr::write_unaligned(mp, ma.target);
        ma.changed = true;
        true
    }
}

pub(super) fn store_meta_upgrade_minor_rs(
    idx: *mut c_void,
    target: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut nblks = 0u32;
    let st = rel_nblocks(idx, &mut nblks, err);
    if !st.is_ok() || nblks == 0 {
        return st;
    }
    let mut a = MinorArg {
        target,
        changed: false,
    };
    meta_update_rs(idx, stamp_minor_cb, ptr::from_mut(&mut a).cast(), err)
}

/* ---- SortRun, HTAB, SyncBatch, CLOG/Vis compatibility helpers ---- */

pub(crate) unsafe fn f1lt_srun_add_rs(
    s: *mut CTombSortRunSet,
    recs: *const c_void,
    n: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: calls Rust `sift_rs_r3_srun_add` directly.
    unsafe { sift_rs_r3_srun_add(s.cast(), recs, n, err) }
}

pub(crate) unsafe fn f1lt_srun_range_rs(
    s: *const CTombSortRunSet,
    lo: u64,
    hi: u64,
    out: *mut *mut c_void,
    n: *mut u32,
    cap: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: calls Rust `sift_rs_r3_srun_range` directly.
    unsafe { sift_rs_r3_srun_range(s.cast(), lo, hi, out, n, cap, err) }
}

pub(crate) unsafe fn f1lt_srun_cur_init_rs(
    c: *mut CTombSortRunCur,
    s: *const CTombSortRunSet,
    run_idx: c_int,
    recsz: u32,
    cxt: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let run_ptr = if run_idx >= 0 {
        // SAFETY: `s` has valid `runs` array of `CSortRun` (32 bytes each).
        unsafe { (*s).runs.cast::<u8>().add(run_idx as usize * 32).cast() }
    } else {
        ptr::null()
    };
    let cx = if cxt.is_null() {
        crate::r3_f1_ct_ffi::f1_host::current_mcxt()
    } else {
        cxt
    };
    // SAFETY: calls Rust `sift_rs_r3_srun_cur_init` directly.
    unsafe { sift_rs_r3_srun_cur_init(c.cast(), run_ptr, recsz, cx, err) }
}

pub(crate) unsafe fn f1lt_srun_cur_seek_rs(
    c: *mut CTombSortRunCur,
    s: *const CTombSortRunSet,
    run_idx: u32,
    lo: u64,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `s.runs` holds `CSortRun` (32 bytes each).
    unsafe {
        let run_ptr = (*s).runs.cast::<u8>().add(run_idx as usize * 32).cast();
        sift_srun_cur_seek(c.cast(), run_ptr, lo);
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn f1lt_srun_cur_peek_rs(
    c: *mut CTombSortRunCur,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: calls Rust `sift_rs_r3_srun_cur_peek` directly.
    unsafe { sift_rs_r3_srun_cur_peek(c.cast(), out, err) }
}

pub(crate) unsafe fn f1lt_srun_cur_next_rs(
    c: *mut CTombSortRunCur,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: calls Rust `sift_srun_cur_next` directly.
    unsafe { sift_srun_cur_next(c.cast()) };
    SiftStatus::Ok
}

pub(crate) unsafe fn f1lt_srun_cur_chunk_rs(
    c: *mut CTombSortRunCur,
    n_out: *mut u32,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: calls Rust `sift_rs_r3_srun_cur_chunk` directly.
    unsafe { sift_rs_r3_srun_cur_chunk(c.cast(), n_out, out, err) }
}

pub(crate) unsafe fn f1lt_hotm_enter_rs(
    hotm_slot: *mut *mut c_void,
    cxt: *mut c_void,
    succ: u64,
    pred: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 0;
    a.p[0] = hotm_slot.cast();
    a.p[1] = cxt;
    a.u[0] = succ;
    a.u[1] = pred;
    pg_op(10, &mut a, err)
}

pub(crate) unsafe fn f1lt_hotm_spill_rs(
    hotm_slot: *mut *mut c_void,
    hotspilled: *mut CTombSortRunSet,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 1;
    // SAFETY: caller provides a valid pointer to non-null HTAB slot.
    a.p[0] = unsafe { *hotm_slot };
    crate::r3_core_ffi::st_try!(pg_op(10, &mut a, err));
    // SAFETY: HTAB was destroyed by `op 10, n[0]=1`.
    unsafe { *hotm_slot = ptr::null_mut() };
    let links = a.p[1].cast::<CHotLink>();
    let n = a.n[1] as usize;
    if n > 0 && !links.is_null() {
        // SAFETY: `links` holds `n` writable `CHotLink` items.
        let sl = unsafe { core::slice::from_raw_parts_mut(links, n) };
        sl.sort_unstable_by_key(|x| x.succ);
    }
    // SAFETY: `hotspilled` and `links` are valid; free `links` afterwards.
    let st = unsafe { f1lt_srun_add_rs(hotspilled, links.cast(), n as u64, err) };
    if !links.is_null() {
        // SAFETY: `links` was `palloc`'d by C.
        unsafe { sift_host_free(links.cast()) };
    }
    st
}

pub(crate) unsafe fn f1lt_tomb_table_count_rs(
    rel: *mut c_void,
    e: *const CSiftSegEntry,
    t: *const CSiftTombLog,
    n_out: *mut u64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid `e` and `t`.
    let (seg, tl) = unsafe { (&*e, &*t) };
    if seg.kind != sift_f1_store::dir_substrate::wire::SiftSegKind::WbufOpen as u8
        || seg.header_blk != tl.hdr
        || tl.last == INVALID_BLOCK_NUMBER
        || crate::r3_f1_ct_ffi::f1_host::sift_f1c_recovery_in_progress()
    {
        // SAFETY: `ok_out` is writable.
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    let (b, page) =
        match crate::r3_f1_ct_ffi::f1_host::read_buf_mode(rel, seg.header_blk, 0, 0, err) {
            Ok(v) => v,
            Err(st) => return st,
        };
    let mut ba = SiftF1PgArgs::default();
    ba.n[0] = 2;
    pg_query(7, &mut ba);
    let st = check_page_rs(rel, b, SIFT_PT_WBUFHEADER, seg.generation, err);
    if !st.is_ok() {
        // SAFETY: `b` is pinned.
        unsafe { crate::r3_f1_ct_ffi::f1_host::ReleaseBuffer(b) };
        return st;
    }
    // SAFETY: `page` is a valid WBUFHEADER page with 8-byte aligned `nentries`.
    let val = unsafe {
        let ptr_n = ptr::addr_of!((*tomb_hdr_ptr(page)).nentries).cast::<A64>();
        (*ptr_n).load(AOrd::Acquire)
    };
    // SAFETY: `b` is pinned; outputs are writable.
    unsafe {
        crate::r3_f1_ct_ffi::f1_host::ReleaseBuffer(b);
        *n_out = val;
        *ok_out = true;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn f1lt_read_tomb_hdr_rs(
    rel: *mut c_void,
    e: *const CSiftSegEntry,
    out: *mut CTombHdrInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid `e`.
    let seg = unsafe { *e };
    let (b, p) = match crate::r3_f1_ct_ffi::f1_host::read_checked_buf(
        rel,
        seg.header_blk,
        PG_BUF_SHARE,
        SIFT_PT_WBUFHEADER,
        seg.generation,
        err,
    ) {
        Ok(v) => v,
        Err(st) => return st,
    };
    let used = buf_page_info(b).used as usize;
    // SAFETY: `p` is a checked WBUFHEADER page; `out` is writable.
    unsafe {
        let th = &*tomb_hdr_ptr(p);
        let lh = &*lane_hdr_ptr(p);
        let o = &mut *out;
        o.nentries = th.nentries;
        o.head = lh.lanes[0].head;
        o.tail = lh.lanes[0].tail;
        o.dir_head = lh.lanes[SIFT_TOMB_DIR_LANE].head;
        o.dir_tail = lh.lanes[SIFT_TOMB_DIR_LANE].tail;
        o.has_chan = used >= SIFT_TOMB_HDR_OFF + SIFT_TOMB_HDR_NOKEYS;
        if o.has_chan {
            o.chan = th.chan;
        }
        o.keys_cover = used >= SIFT_TOMB_HDR_OFF + SIFT_TOMB_HDR_SIZE;
        if o.keys_cover {
            o.keys = th.keys;
        }
        UnlockReleaseBuffer(b);
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn f1lt_read_tomb_page_rs(
    rel: *mut c_void,
    generation: u64,
    blk: u32,
    from: u32,
    published: bool,
    remaining: u64,
    read_out: *mut CSiftTombPageRead,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut buf = INVALID_BUFFER;
    let mut p = ptr::null_mut();
    let mut cond = false;
    let mode = if published { 0 } else { PG_BUF_SHARE };
    crate::r3_core_ffi::st_try!(read_buf_op(
        rel,
        blk,
        0,
        INVALID_BUFFER,
        mode,
        &mut buf,
        &mut p,
        &mut cond,
        err,
    ));
    let release = |b: i32| unsafe {
        if !published {
            crate::r3_f1_ct_ffi::f1_host::LockBuffer(b, 0);
        }
        crate::r3_f1_ct_ffi::f1_host::ReleaseBuffer(b);
    };
    let st = check_page_rs(rel, buf, SIFT_PT_WBUFDATA, generation, err);
    if !st.is_ok() {
        release(buf);
        return st;
    }
    // SAFETY: `p` is a checked WBUFDATA page.
    let tp = unsafe { tomb_page_ptr(p) };
    let nent = unsafe { (*ptr::addr_of!((*tp).nent).cast::<AtomicU32>()).load(AOrd::Relaxed) };
    if nent as usize > SIFT_TOMB_CAP || from > nent {
        release(buf);
        let msg = format!("Tombstone page {blk} lists {nent} entries, {SIFT_TOMB_CAP} fit.");
        return tomb_corrupt_rs(rel, &msg, err);
    }
    let (final_nent, next) = if published && u64::from(nent - from) >= remaining {
        (from + remaining as u32, INVALID_BLOCK_NUMBER)
    } else {
        // SAFETY: `tp` is valid.
        let nx = unsafe { (*tp).next };
        if published && nx == INVALID_BLOCK_NUMBER {
            release(buf);
            return tomb_corrupt_rs(
                rel,
                "Tombstone log ends before its published entry count.",
                err,
            );
        }
        (nent, nx)
    };
    // SAFETY: `read_out` is writable and `final_nent - from <= SIFT_TOMB_CAP`.
    unsafe {
        let r = &mut *read_out;
        r.nent = final_nent;
        r.next = next;
        let cnt = (final_nent - from) as usize;
        if cnt > 0 {
            ptr::copy_nonoverlapping(
                tomb_ents_ptr(p).add(from as usize),
                r.entries.as_mut_ptr(),
                cnt,
            );
        }
    }
    release(buf);
    SiftStatus::Ok
}

pub(crate) fn jdir_validate_buf_rs(
    rel: *mut c_void,
    buf: i32,
    generation: u64,
    blk: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::r3_core_ffi::st_try!(check_page_rs(rel, buf, SIFT_PT_WBUFDATA, generation, err));
    let info = buf_page_info(buf);
    let (_v2, crc_ok, _) = pjdir_query(info.page);
    // SAFETY: `info.page` is a valid checked page.
    let dp = unsafe { *pjdir_page_ptr(info.page) };
    // SAFETY: calls Rust `sift_rs_f1_jdir_validate` directly.
    unsafe {
        sift_rs_f1_jdir_validate(
            rel,
            blk,
            info.used,
            dp.head.flags,
            dp.magic,
            dp.version,
            dp.head.nrecs,
            crc_ok,
            err,
        )
    }
}

pub(crate) unsafe fn f1lt_jdir_read_page_rs(
    rel: *mut c_void,
    generation: u64,
    blk: u32,
    from_pos: u16,
    ents_out: *mut CPairJournalPageSummaryV1,
    cap_out: u16,
    snap_out: *mut CPjdirPageSnapshot,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut b = INVALID_BUFFER;
    let mut p = ptr::null_mut();
    crate::r3_core_ffi::st_try!(lane_read_locked_rs(
        rel,
        blk,
        PG_BUF_SHARE as i32,
        &mut b,
        &mut p,
        err
    ));
    let st = jdir_validate_buf_rs(rel, b, generation, blk, err);
    if !st.is_ok() {
        // SAFETY: `b` is locked and pinned.
        unsafe { UnlockReleaseBuffer(b) };
        return st;
    }
    let (v2, _, _) = pjdir_query(p);
    // SAFETY: `p` is a validated PJDIR page; outputs are writable.
    unsafe {
        let dp = *pjdir_page_ptr(p);
        let nr = dp.head.nrecs;
        (*snap_out).nrecs = nr;
        (*snap_out).next = dp.head.next;
        let ncopy = if from_pos < nr {
            (nr - from_pos).min(cap_out)
        } else {
            0
        };
        if ncopy > 0 {
            ptr::copy_nonoverlapping(
                pjdir_ents_ptr(p, v2).add(from_pos as usize),
                ents_out,
                ncopy as usize,
            );
        }
        UnlockReleaseBuffer(b);
    }
    SiftStatus::Ok
}

pub(super) fn jpages_store_rs(
    log: *mut CSiftTombLog,
    generation: u64,
    s: &CPairJournalPageSummaryV1,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if log.is_null() {
        return SiftStatus::Ok;
    }
    visit_phase(2);
    // SAFETY: `log` is a valid `CSiftTombLog`.
    unsafe {
        let l = &mut *log;
        if l.journal_pages.is_null() {
            let p = sift_host_alloc(
                l.cxt.cast(),
                ptr::null_mut(),
                size_of::<SiftJournalPages>(),
                8,
                true,
                err,
            );
            if p.is_null() {
                return SiftStatus::ErrOom;
            }
            (*p.cast::<SiftJournalPages>()).dir_blk = INVALID_BLOCK_NUMBER;
            l.journal_pages = p;
        }
        let jp = &mut *(l.journal_pages.cast::<SiftJournalPages>());
        let sl = &mut jp.page[(s.block as usize) % 512];
        sl.generation = generation;
        sl.sum = *s;
    }
    SiftStatus::Ok
}

pub(super) fn tomb_jdir_init_page_rs(p: *mut u8, v2: bool) {
    let (init_b, _) = pjdir_geom(v2);
    // SAFETY: `p` is a writable page buffer.
    unsafe {
        sift_lane_init_page(p, init_b);
        let dp = &mut *pjdir_page_ptr(p);
        dp.head.flags = SIFT_WBUFPAGE_PJDIR;
        dp.magic = if v2 {
            SIFT_PJDIR_V2_MAGIC
        } else {
            SIFT_PJDIR_MAGIC
        };
        dp.version = if v2 {
            SIFT_PJDIR_V2_VERSION
        } else {
            SIFT_PJDIR_VERSION
        };
        dp.reserved = 0;
    }
    if v2 {
        pjdir_seal(p);
    }
}

pub(super) fn jdir_put_summary_rs(
    dp: *mut u8,
    v2: bool,
    idx: u16,
    sum: &CPairJournalPageSummaryV1,
) {
    let (init_b, _) = pjdir_geom(v2);
    // SAFETY: `dp` is a writable registered PJDIR page copy and `idx < cap`.
    unsafe {
        *pjdir_ents_ptr(dp, v2).add(idx as usize) = *sum;
        (*lane_head_ptr(dp)).nrecs = idx + 1;
    }
    page_set_used(
        dp,
        (init_b + (idx as usize + 1) * size_of::<CPairJournalPageSummaryV1>()) as u32,
    );
    pjdir_seal(dp);
}
