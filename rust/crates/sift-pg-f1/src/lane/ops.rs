use sift_pg_sys::pg::{UnlockReleaseBuffer, pg_verifymbstr};
pub(crate) mod prelude {
    pub(crate) use crate::common::LockedBuf;
    pub(crate) use crate::consts::{SIFT_BLCKSZ, SIFT_LANES, SIFT_PAGE_DATA_OFFSET};
    pub(crate) use crate::host::sift_warn_due;
    pub(crate) use crate::lane::lane::{
        CSiftWbufHeaderData, sift_lane_init_header, sift_lane_init_page, sift_lane_npages, sift_lane_swap_active,
    };
    pub(crate) use crate::store::freelist_ops::{sift_rs_f1_alloc_extent, try_alloc_page};
    pub(crate) use crate::store::host::{
        MAX_GENERIC_XLOG_PAGES, PG_BUF_COND, PG_BUF_EXCL, PG_BUF_SHARE, PG_ELEVEL_ERROR, PG_ELEVEL_WARNING,
        PG_ERRCODE_FEATURE_NOT_SUPPORTED, PG_ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE,
        PG_ERRCODE_PROGRAM_LIMIT_EXCEEDED, SIFT_ACTIVE_LOCK_BLKNO, SIFT_PT_WBUFDATA, SIFT_PT_WBUFHEADER,
        SIFT_WBUF_SUMMARY_MAGIC, SIFT_WBUF_SUMMARY_OFF, SIFT_WBUFPAGE_SEALED, buf_page_info, page_set_used,
        rel_name_string, try_check_interrupts, try_check_page, try_lock_buf, try_lock_page, try_quote_ident,
        try_raise_ereport, try_raise_store_corrupt, try_read_buf, try_read_buf_full, try_read_checked_buf,
        try_rel_nblocks, try_xlog_edit_one, try_xlog_finish, try_xlog_register, try_xlog_start, unlock_page,
    };
    pub(crate) use crate::store::ops::{CSiftDirChange, CSiftDirSnapshot, sift_dir_free, try_dir_read};
    pub(crate) use crate::store::store::try_store_new_gen;
    pub(crate) use crate::store::types::CSiftSegEntry;
    pub(crate) use crate::store::upd_run::try_dir_update;
    pub(crate) use core::ffi::{c_char, c_int, c_void};
    pub(crate) use core::mem::size_of;
    pub(crate) use core::ptr;
    pub(crate) use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
    pub(crate) use sift_abi::{SiftErrBuf, SiftStatus};
    pub(crate) use sift_f1_store::dir_substrate::wire::SiftSegKind;
    pub(crate) use sift_host::SiftError;
    pub(crate) use sift_pg_base::pg::frame::{pg_result, pg_result_out};
}
use self::prelude::*;
use crate::bm25::bm25::{LaneRecords, LaneSkip, RowIsDead};
use crate::lane::lane::lane_block_list;
pub(crate) use crate::lane::write::{lane_grow_rs, lane_lock_tail_rs};
use crate::store::shims::sift_f1lt_stats_add;
use sift_abi::bytes::{PageBytes, u32_at};
use sift_f1_store::lane::LaneCursor;
use sift_pg_base::pg::guard;
pub(crate) const SIFT_WARN_BUFFER_OPEN: u32 = 1;
pub(crate) use crate::abi::consts::SIFT_META_FAILURES_MASK;
pub(crate) const SIFT_MAINT_ERRMSG_LEN: usize = 192;
pub(crate) use crate::consts::{SIFT_META_OFF_ANALYZER_HASH, SIFT_META_OFF_FLAGS};
pub(crate) const SIFT_META_OFF_MAINT_FAILED_AT: usize = 64;
pub(crate) const SIFT_META_OFF_MAINT_ERRMSG: usize = 76;
/// C-ABI `SiftLanePageHead` (`src/core/f1/lane.h`, 8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct CSiftLanePageHead {
    pub next: u32,
    pub nrecs: u16,
    pub flags: u16,
}
#[repr(C)]
pub(crate) struct LaneSwapArg {
    pub(crate) sealed: u64,
    pub(crate) fresh: CSiftSegEntry,
    pub(crate) hash: u32,
}
#[repr(C)]
pub(crate) struct CSiftWbufSummaryData {
    pub(crate) magic: u32,
    pub(crate) flags: u32,
    pub(crate) ndocs: u64,
    pub(crate) sum_dl: u64,
}
#[inline]
pub unsafe fn lane_hdr_ptr(page: *mut u8) -> *mut CSiftWbufHeaderData {
    unsafe { page.add(SIFT_PAGE_DATA_OFFSET).cast() }
}
#[inline]
pub(crate) unsafe fn lane_head_ptr(page: *mut u8) -> *mut CSiftLanePageHead {
    unsafe { page.add(SIFT_PAGE_DATA_OFFSET).cast() }
}
#[inline]
pub(crate) fn segs_have_layout(segs: &[CSiftSegEntry]) -> bool {
    segs.iter().any(|s| {
        s.kind == SiftSegKind::Immutable as u8
            || s.kind == SiftSegKind::WbufOpen as u8
            || s.kind == SiftSegKind::WbufSealed as u8
    })
}
pub(crate) fn try_lane_read_locked(
    index: *mut sift_abi::HostRel,
    blk: u32,
    mode: i32,
) -> Result<(i32, *mut u8), SiftError> {
    try_read_buf(index, blk, 0, mode as u32)
}
pub fn lane_read_locked_rs(
    index: *mut sift_abi::HostRel,
    blk: u32,
    mode: i32,
    buf_out: &mut i32,
    page_out: &mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let (b, p) = try_lane_read_locked(index, blk, mode)?;
            *buf_out = b;
            *page_out = p;
            Ok(())
        })
    }
}
pub(crate) fn lane_read_header_rs(
    index: *mut sift_abi::HostRel,
    e: &CSiftSegEntry,
) -> Result<CSiftWbufHeaderData, SiftError> {
    let (buf, page) = try_read_checked_buf(index, e.header_blk, PG_BUF_SHARE, SIFT_PT_WBUFHEADER as u32, e.generation)?;
    let _guard = LockedBuf::new(buf, page);
    Ok(unsafe { *lane_hdr_ptr(page) })
}
/// Copies a page of write buffer `generation`, only its header when `skip` leaves it out. Returns whether it did.
pub(crate) fn lane_copy_page_rs(
    index: *mut sift_abi::HostRel,
    generation: u64,
    blk: u32,
    page: &mut PageBytes,
    hdrsize: usize,
    skip: Option<LaneSkip<'_>>,
) -> Result<bool, SiftError> {
    let (buf, ptr) = try_read_checked_buf(index, blk, PG_BUF_SHARE, SIFT_PT_WBUFDATA as u32, generation)?;
    let held = LockedBuf::new(buf, ptr);
    let used = buf_page_info(buf).used as usize;
    let skipped = skip.map_or(Ok(false), |skip| skip(held.bytes()))?;
    let len = if skipped { SIFT_PAGE_DATA_OFFSET + hdrsize } else { SIFT_BLCKSZ };
    page[..len].copy_from_slice(&held.bytes()[..len]);
    drop(held);
    if used < hdrsize {
        let msg = format!("Write buffer block {blk} of segment {generation} is truncated.");
        try_raise_store_corrupt(index, &msg)?;
    }
    Ok(skipped)
}
/// A cursor on the first page of the write buffer `entry`.
///
/// # Safety
/// `index` is an open relation.
pub unsafe fn sift_lane_open(index: *mut sift_abi::HostRel, entry: &CSiftSegEntry) -> Result<LaneCursor, SiftError> {
    Ok(LaneCursor::new(lane_read_header_rs(index, entry)?.lanes.map(|lane| lane.head)))
}
/// Copies the next page of the write buffer to `page`. Returns whether `skip` left its records out, or `None`
/// after the last page.
///
/// # Safety
/// `index` is an open relation.
pub unsafe fn sift_lane_next(
    index: *mut sift_abi::HostRel,
    generation: u64,
    cursor: &mut LaneCursor,
    page: &mut PageBytes,
    hdrsize: usize,
    skip: Option<LaneSkip<'_>>,
) -> Result<Option<bool>, SiftError> {
    let Some(blk) = cursor.next_block() else {
        return Ok(None);
    };
    let skipped = lane_copy_page_rs(index, generation, blk, page, hdrsize, skip)?;
    cursor.passed(blk, u32_at(page, SIFT_PAGE_DATA_OFFSET));
    Ok(Some(skipped))
}
pub(crate) fn f1lt_read_next_blk_rs(
    index: *mut sift_abi::HostRel,
    blk: u32,
    generation: u64,
) -> Result<u32, SiftError> {
    let (buf, page) = try_read_checked_buf(index, blk, PG_BUF_SHARE, SIFT_PT_WBUFDATA as u32, generation)?;
    let next = unsafe { (*lane_head_ptr(page)).next };
    unsafe { UnlockReleaseBuffer(buf) };
    Ok(next)
}
/// Flags the records of dead rows in the write buffer `entry`, adds to `stats`, and returns how many.
///
/// # Safety
/// `index` is an open relation, `dead` can be called with `state`, and `stats` is null or valid.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_lane_bulkdelete(
    index: *mut sift_abi::HostRel,
    entry: &CSiftSegEntry,
    hdrsize: usize,
    records: LaneRecords<'_>,
    flag: fn(&mut PageBytes, usize),
    dead: RowIsDead,
    state: *mut c_void,
    stats: *mut sift_abi::handles::SiftAggScanStats,
) -> Result<i64, SiftError> {
    let (mut live, mut removed, mut found) = (0i64, 0i64, Vec::new());
    let mut page: PageBytes = [0; SIFT_BLCKSZ];
    // SAFETY: the relation is open.
    for blk in unsafe { lane_block_list(index, entry) }? {
        lane_copy_page_rs(index, entry.generation, blk, &mut page, hdrsize, None)?;
        found.clear();
        records(&page, &mut found)?;
        let all = found.len();
        let rows = &mut found[..];
        // SAFETY: the callback is valid for `state`, and takes the address of a row that lives here.
        let ndead = guard(|| unsafe {
            let mut n = 0;
            for i in 0..rows.len() {
                if dead(&raw mut rows[i].1, state) {
                    rows[n] = rows[i];
                    n += 1;
                }
            }
            n
        })?;
        if ndead > 0 {
            let (buf, ptr) = try_lane_read_locked(index, blk, PG_BUF_EXCL as i32)?;
            let _held = LockedBuf::new(buf, ptr);
            try_xlog_edit_one(index, buf, 0, |page| found[..ndead].iter().for_each(|&(at, _)| flag(page, at)))?;
        }
        removed += ndead as i64;
        live += (all - ndead) as i64;
        try_check_interrupts()?;
    }
    sift_f1lt_stats_add(stats, live, removed);
    Ok(removed)
}
pub(crate) fn lane_step_rs(index: *mut sift_abi::HostRel, generation: u64, steps: &mut u32) -> Result<(), SiftError> {
    try_check_interrupts()?;
    *steps = steps.wrapping_add(1);
    if *steps > 1024 && *steps > try_rel_nblocks(index)? {
        let msg = format!("A lane of write buffer {generation} is a cycle.");
        return try_raise_store_corrupt(index, &msg);
    }
    Ok(())
}
pub(crate) fn links_to_rs(
    index: *mut sift_abi::HostRel,
    generation: u64,
    mut blk: u32,
    stop: u32,
) -> Result<(u32, u32), SiftError> {
    let (mut n, mut steps, mut last) = (0u32, 0u32, blk);
    while blk != stop {
        lane_step_rs(index, generation, &mut steps)?;
        blk = f1lt_read_next_blk_rs(index, blk, generation)?;
        if blk == INVALID_BLOCK_NUMBER {
            break;
        }
        n += 1;
        last = blk;
    }
    Ok((last, n))
}
pub(crate) fn find_kind(snap: *const CSiftDirSnapshot, kind: u8) -> Option<CSiftSegEntry> {
    let segs = unsafe { (*snap).segs_slice() };
    segs.iter().copied().find(|s| s.kind == kind)
}
pub(crate) fn last_failure_str(snap: *const CSiftDirSnapshot) -> Option<String> {
    unsafe {
        let meta = &(*snap).meta;
        let flags = u32::from_ne_bytes(meta[SIFT_META_OFF_FLAGS..SIFT_META_OFF_FLAGS + 4].try_into().ok()?);
        let failed_at =
            i64::from_ne_bytes(meta[SIFT_META_OFF_MAINT_FAILED_AT..SIFT_META_OFF_MAINT_FAILED_AT + 8].try_into().ok()?);
        if (flags & SIFT_META_FAILURES_MASK) == 0 || failed_at == 0 {
            return None;
        }
        let mut msg = [0u8; SIFT_MAINT_ERRMSG_LEN];
        msg.copy_from_slice(&meta[SIFT_META_OFF_MAINT_ERRMSG..SIFT_META_OFF_MAINT_ERRMSG + SIFT_MAINT_ERRMSG_LEN]);
        msg[SIFT_MAINT_ERRMSG_LEN - 1] = 0;
        let len = msg.iter().position(|&b| b == 0).unwrap_or(0);
        if len == 0 {
            return None;
        }
        if pg_verifymbstr(msg.as_ptr().cast(), len as i32, true) {
            Some(String::from_utf8_lossy(&msg[..len]).into_owned())
        } else {
            None
        }
    }
}
pub(crate) unsafe extern "C" fn swap_active_cb(
    _m: *mut sift_abi::handles::SiftMetaPageData,
    d: *mut sift_abi::handles::SiftDirectoryData,
    _x: *mut c_void,
    a: *mut c_void,
) {
    unsafe {
        let s = &*(a.cast::<LaneSwapArg>());
        sift_lane_swap_active(d.cast(), s.sealed, &s.fresh);
    }
}
pub(crate) unsafe extern "C" fn open_first_cb(
    m: *mut sift_abi::handles::SiftMetaPageData,
    d: *mut sift_abi::handles::SiftDirectoryData,
    x: *mut c_void,
    a: *mut c_void,
) {
    unsafe {
        let dir = d.cast::<crate::store::types::CSiftF1DirHeader>();
        let nsegs = crate::store::types::CSiftF1DirHeader::nsegs(dir) as usize;
        let segs_ptr = crate::store::types::CSiftF1DirHeader::segs_mut_ptr::<CSiftSegEntry>(dir);
        let segs = sift_pg_base::guard::opt_slice(segs_ptr, nsegs);
        if !segs_have_layout(segs) {
            let s = &*(a.cast::<LaneSwapArg>());
            let meta = m.cast::<crate::store::types::CSiftF1MetaPage>();
            ptr::write_unaligned(&raw mut (*meta).analyzer_hash, s.hash);
        }
        swap_active_cb(m, d, x, a);
    }
}
pub(crate) fn new_wbuf_seg_rs(
    index: *mut sift_abi::HostRel,
    hdrsize: usize,
    format: u16,
    flags: u16,
) -> Result<CSiftSegEntry, SiftError> {
    unsafe {
        let generation = try_store_new_gen(index)?;
        let mut bufs = [INVALID_BUFFER; SIFT_LANES + 1];
        bufs[0] = try_alloc_page(index, SIFT_PT_WBUFHEADER, generation)?;
        let mut first = INVALID_BLOCK_NUMBER;
        if let Err(e) = sift_rs_f1_alloc_extent(
            index,
            SIFT_LANES as u32,
            SIFT_PT_WBUFDATA,
            generation,
            bufs.as_mut_ptr().add(1),
            &mut first,
        ) {
            UnlockReleaseBuffer(bufs[0]);
            return Err(e);
        }
        let hdr_blk = buf_page_info(bufs[0]).blk;
        let write_res = (|| -> Result<(), SiftError> {
            for i in (0..=SIFT_LANES).step_by(MAX_GENERIC_XLOG_PAGES) {
                let n = MAX_GENERIC_XLOG_PAGES.min(SIFT_LANES + 1 - i);
                let mut xs = try_xlog_start(index)?;
                for j in 0..n {
                    let p = try_xlog_register(&mut xs, bufs[i + j], 0)?;
                    if i + j == 0 {
                        sift_lane_init_header(p, generation, first, SIFT_LANES as i32);
                        if flags == 0 {
                            let sum =
                                CSiftWbufSummaryData { magic: SIFT_WBUF_SUMMARY_MAGIC, flags: 0, ndocs: 0, sum_dl: 0 };
                            sift_pg_base::guard::copy_opt(
                                ptr::from_ref(&sum).cast::<u8>(),
                                p.add(SIFT_PAGE_DATA_OFFSET + SIFT_WBUF_SUMMARY_OFF),
                                size_of::<CSiftWbufSummaryData>(),
                            );
                            page_set_used(p, (SIFT_WBUF_SUMMARY_OFF + size_of::<CSiftWbufSummaryData>()) as u32);
                        }
                    } else {
                        sift_lane_init_page(p, hdrsize);
                    }
                }
                try_xlog_finish(&mut xs)?;
            }
            Ok(())
        })();
        for &b in &bufs {
            if b != INVALID_BUFFER {
                UnlockReleaseBuffer(b);
            }
        }
        write_res?;
        Ok(CSiftSegEntry {
            generation,
            kind: SiftSegKind::WbufOpen as u8,
            format: format as u8,
            flags,
            header_blk: hdr_blk,
            ..CSiftSegEntry::default()
        })
    }
}
pub(crate) fn f1lt_flag_chains_rs(
    index: *mut sift_abi::HostRel,
    entry: &CSiftSegEntry,
    whole: bool,
) -> Result<(), SiftError> {
    unsafe {
        let mut hdr = lane_read_header_rs(index, entry)?;
        for l in 0..SIFT_LANES {
            let mut blk = if whole { hdr.lanes[l].head } else { hdr.lanes[l].tail };
            let mut steps = 0u32;
            while blk != INVALID_BLOCK_NUMBER {
                lane_step_rs(index, entry.generation, &mut steps)?;
                let (b, p) = try_read_checked_buf(index, blk, PG_BUF_EXCL, SIFT_PT_WBUFDATA as u32, entry.generation)?;
                let _guard = LockedBuf::new(b, p);
                let head = *lane_head_ptr(p);
                blk = head.next;
                if (whole || blk == INVALID_BLOCK_NUMBER) && (head.flags & SIFT_WBUFPAGE_SEALED) == 0 {
                    try_xlog_edit_one(index, b, 0, |wp| {
                        (*lane_head_ptr(wp.as_mut_ptr())).flags |= SIFT_WBUFPAGE_SEALED;
                    })?;
                }
            }
        }
        hdr = lane_read_header_rs(index, entry)?;
        let mut last = [INVALID_BLOCK_NUMBER; SIFT_LANES];
        let mut more = [0u32; SIFT_LANES];
        let mut lag = 0u32;
        for l in 0..SIFT_LANES {
            if hdr.lanes[l].tail != INVALID_BLOCK_NUMBER {
                let (la, mo) = links_to_rs(index, entry.generation, hdr.lanes[l].tail, INVALID_BLOCK_NUMBER)?;
                last[l] = la;
                more[l] = mo;
                lag += mo;
            }
        }
        if lag > 0 {
            let (hb, hp) = try_lane_read_locked(index, entry.header_blk, PG_BUF_EXCL as i32)?;
            let _guard = LockedBuf::new(hb, hp);
            try_xlog_edit_one(index, hb, 0, |wp| {
                let hd = &mut *lane_hdr_ptr(wp.as_mut_ptr());
                for l in 0..SIFT_LANES {
                    if more[l] > 0 && hd.lanes[l].tail == hdr.lanes[l].tail {
                        hd.lanes[l].tail = last[l];
                        hd.lanes[l].npages += more[l];
                    }
                }
            })?;
        }
        Ok(())
    }
}
