pub(crate) mod prelude {
    pub(crate) use crate::common::LockedBuf;
    pub(crate) use crate::consts::{SIFT_BLCKSZ, SIFT_LANES, SIFT_PAGE_DATA_OFFSET};
    pub(crate) use crate::host::sift_warn_due;
    pub(crate) use crate::lane::lane::{
        CSiftWbufHeaderData, sift_lane_init_header, sift_lane_init_page, sift_lane_npages,
        sift_lane_swap_active, sift_rs_f1_lane_blocks,
    };
    pub(crate) use crate::store::freelist_ops::{sift_rs_f1_alloc_extent, try_alloc_page};
    pub(crate) use crate::store::host::{
        MAX_GENERIC_XLOG_PAGES, PG_BUF_COND, PG_BUF_EXCL, PG_BUF_SHARE, PG_ELEVEL_ERROR,
        PG_ELEVEL_WARNING, PG_ERRCODE_FEATURE_NOT_SUPPORTED,
        PG_ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE, PG_ERRCODE_PROGRAM_LIMIT_EXCEEDED,
        SIFT_ACTIVE_LOCK_BLKNO, SIFT_PT_WBUFDATA, SIFT_PT_WBUFHEADER, SIFT_WBUF_SUMMARY_MAGIC,
        SIFT_WBUF_SUMMARY_OFF, SIFT_WBUFPAGE_SEALED, UnlockReleaseBuffer, buf_page_info,
        page_set_used, pg_verifymbstr, rel_name_string, try_check_interrupts, try_check_page,
        try_lock_buf, try_lock_page, try_quote_ident, try_raise_ereport, try_raise_store_corrupt,
        try_read_buf, try_read_buf_full, try_read_checked_buf, try_rel_nblocks, try_xlog_edit_one,
        try_xlog_finish, try_xlog_register, try_xlog_start, unlock_page,
    };
    pub(crate) use crate::store::ops::{
        CSiftDirChange, CSiftDirSnapshot, sift_dir_free, try_dir_read,
    };
    pub(crate) use crate::store::store::try_store_new_gen;
    pub(crate) use crate::store::types::CSiftSegEntry;
    pub(crate) use crate::store::upd_run::try_dir_update;
    pub(crate) use core::ffi::{c_char, c_int, c_void};
    pub(crate) use core::mem::size_of;
    pub(crate) use core::ptr;
    pub(crate) use sift_abi::ffi::CItemPointerData;
    pub(crate) use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
    pub(crate) use sift_abi::{SiftErrBuf, SiftStatus};
    pub(crate) use sift_f1_store::dir_substrate::wire::SiftSegKind;
    pub(crate) use sift_host::SiftError;
    pub(crate) use sift_pg_base::pg::frame::{pg_result, pg_result_out};
}
use self::prelude::*;
pub(crate) use crate::lane::write::{f1lt_lane_blocks_rs, lane_grow_rs, lane_lock_tail_rs};
use crate::store::host::StoreCallback;
use sift_pg_base::pg_leaf;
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
    let (buf, page) = try_read_checked_buf(
        index,
        e.header_blk,
        PG_BUF_SHARE,
        SIFT_PT_WBUFHEADER as u32,
        e.generation,
    )?;
    let _guard = LockedBuf::new(buf, page);
    Ok(unsafe { *lane_hdr_ptr(page) })
}
pub(crate) fn lane_copy_page_rs(
    index: *mut sift_abi::HostRel,
    generation: u64,
    blk: u32,
    dst: *mut u8,
    hdrsize: usize,
) -> Result<(), SiftError> {
    let (buf, page) = try_read_checked_buf(
        index,
        blk,
        PG_BUF_SHARE,
        SIFT_PT_WBUFDATA as u32,
        generation,
    )?;
    let used = buf_page_info(buf).used as usize;
    unsafe {
        sift_pg_base::guard::copy_opt(page, dst, SIFT_BLCKSZ);
        UnlockReleaseBuffer(buf);
    }
    if used < hdrsize {
        let msg = format!("Write buffer block {blk} of segment {generation} is truncated.");
        return try_raise_store_corrupt(index, &msg);
    }
    Ok(())
}
pub(crate) fn f1lt_read_next_blk_rs(
    index: *mut sift_abi::HostRel,
    blk: u32,
    generation: u64,
) -> Result<u32, SiftError> {
    let (buf, page) = try_read_checked_buf(
        index,
        blk,
        PG_BUF_SHARE,
        SIFT_PT_WBUFDATA as u32,
        generation,
    )?;
    let next = unsafe { (*lane_head_ptr(page)).next };
    unsafe { UnlockReleaseBuffer(buf) };
    Ok(next)
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f1lt_lane_iter_copy_rs(
    index: *mut sift_abi::HostRel,
    e: *const CSiftSegEntry,
    blk: u32,
    hdrsize: usize,
    dst: *mut u8,
    skip: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool>,
    skip_arg: *mut c_void,
    skipped_out: *mut bool,
    next_out: *mut u32,
) -> Result<(), SiftError> {
    unsafe {
        let seg = *e;
        if let Some(skip_fn) = skip {
            let (buf, page) = try_read_checked_buf(
                index,
                blk,
                PG_BUF_SHARE,
                SIFT_PT_WBUFDATA as u32,
                seg.generation,
            )?;
            let guard = LockedBuf::new(buf, page);
            let skipped =
                pg_leaf!(StoreCallback; n0: 0, p0: skip_fn as *mut u8, p1: skip_arg, p2: page)
                    .try_run()?
                    .b0;
            let used = buf_page_info(buf).used as usize;
            let copy_len = if skipped {
                SIFT_PAGE_DATA_OFFSET + hdrsize
            } else {
                SIFT_BLCKSZ
            };
            sift_pg_base::guard::copy_opt(page, dst, copy_len);
            drop(guard);
            sift_pg_base::guard::write_opt(skipped_out, skipped);
            if used < hdrsize {
                let msg = format!(
                    "Write buffer block {blk} of segment {} is truncated.",
                    seg.generation
                );
                return try_raise_store_corrupt(index, &msg);
            }
        } else {
            lane_copy_page_rs(index, seg.generation, blk, dst, hdrsize)?;
        }
        if !next_out.is_null() {
            *next_out = (*lane_head_ptr(dst)).next;
        }
        Ok(())
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f1lt_lane_bulkdelete_page_rs(
    index: *mut sift_abi::HostRel,
    blk: u32,
    scratch: *mut u8,
    collect: unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        *mut usize,
        *mut CItemPointerData,
    ) -> c_int,
    flag: unsafe extern "C" fn(*mut c_void, usize),
    arg: *mut c_void,
    cb: unsafe extern "C" fn(*mut CItemPointerData, *mut c_void) -> bool,
    cbstate: *mut c_void,
    offs: *mut usize,
    tids: *mut CItemPointerData,
) -> Result<(i64, i64), SiftError> {
    unsafe {
        let n = pg_leaf!(StoreCallback; n0: 2, p0: collect as *mut u8, p1: arg, p2: scratch, p3: offs, p4: tids)
            .try_run()?
            .i0 as usize;
        let (mut ndead, mut live) = (0usize, 0i64);
        for k in 0..n {
            if pg_leaf!(StoreCallback; n0: 3, p0: cb as *mut u8, p1: tids.add(k), p2: cbstate)
                .try_run()?
                .b0
            {
                *offs.add(ndead) = *offs.add(k);
                ndead += 1;
            } else {
                live += 1;
            }
        }
        if ndead > 0 {
            let (buf, pg) = try_lane_read_locked(index, blk, PG_BUF_EXCL as i32)?;
            let _guard = LockedBuf::new(buf, pg);
            let mut xs = try_xlog_start(index)?;
            let wp = try_xlog_register(&mut xs, buf, 0)?;
            for k in 0..ndead {
                pg_leaf!(StoreCallback; n0: 4, p0: flag as *mut u8, p1: wp, u0: (*offs.add(k)) as u64)
                    .try_call()?;
            }
            try_xlog_finish(&mut xs)?;
        }
        Ok((live, ndead as i64))
    }
}
pub(crate) fn lane_step_rs(
    index: *mut sift_abi::HostRel,
    generation: u64,
    steps: &mut u32,
) -> Result<(), SiftError> {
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
        let flags = u32::from_ne_bytes(
            meta[SIFT_META_OFF_FLAGS..SIFT_META_OFF_FLAGS + 4]
                .try_into()
                .ok()?,
        );
        let failed_at = i64::from_ne_bytes(
            meta[SIFT_META_OFF_MAINT_FAILED_AT..SIFT_META_OFF_MAINT_FAILED_AT + 8]
                .try_into()
                .ok()?,
        );
        if (flags & SIFT_META_FAILURES_MASK) == 0 || failed_at == 0 {
            return None;
        }
        let mut msg = [0u8; SIFT_MAINT_ERRMSG_LEN];
        msg.copy_from_slice(
            &meta[SIFT_META_OFF_MAINT_ERRMSG..SIFT_META_OFF_MAINT_ERRMSG + SIFT_MAINT_ERRMSG_LEN],
        );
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
            let mut i = 0usize;
            while i <= SIFT_LANES {
                let n = MAX_GENERIC_XLOG_PAGES.min(SIFT_LANES + 1 - i);
                let mut xs = try_xlog_start(index)?;
                for j in 0..n {
                    let p = try_xlog_register(&mut xs, bufs[i + j], 0)?;
                    if i + j == 0 {
                        sift_lane_init_header(p, generation, first, SIFT_LANES as i32);
                        if flags == 0 {
                            let sum = CSiftWbufSummaryData {
                                magic: SIFT_WBUF_SUMMARY_MAGIC,
                                flags: 0,
                                ndocs: 0,
                                sum_dl: 0,
                            };
                            sift_pg_base::guard::copy_opt(
                                ptr::from_ref(&sum).cast::<u8>(),
                                p.add(SIFT_PAGE_DATA_OFFSET + SIFT_WBUF_SUMMARY_OFF),
                                size_of::<CSiftWbufSummaryData>(),
                            );
                            page_set_used(
                                p,
                                (SIFT_WBUF_SUMMARY_OFF + size_of::<CSiftWbufSummaryData>()) as u32,
                            );
                        }
                    } else {
                        sift_lane_init_page(p, hdrsize);
                    }
                }
                try_xlog_finish(&mut xs)?;
                i += MAX_GENERIC_XLOG_PAGES;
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
            let mut blk = if whole {
                hdr.lanes[l].head
            } else {
                hdr.lanes[l].tail
            };
            let mut steps = 0u32;
            while blk != INVALID_BLOCK_NUMBER {
                lane_step_rs(index, entry.generation, &mut steps)?;
                let (b, p) = try_read_checked_buf(
                    index,
                    blk,
                    PG_BUF_EXCL,
                    SIFT_PT_WBUFDATA as u32,
                    entry.generation,
                )?;
                let _guard = LockedBuf::new(b, p);
                let head = *lane_head_ptr(p);
                blk = head.next;
                if (whole || blk == INVALID_BLOCK_NUMBER)
                    && (head.flags & SIFT_WBUFPAGE_SEALED) == 0
                {
                    try_xlog_edit_one(index, b, 0, |wp| {
                        (*lane_head_ptr(wp)).flags |= SIFT_WBUFPAGE_SEALED;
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
                let (la, mo) = links_to_rs(
                    index,
                    entry.generation,
                    hdr.lanes[l].tail,
                    INVALID_BLOCK_NUMBER,
                )?;
                last[l] = la;
                more[l] = mo;
                lag += mo;
            }
        }
        if lag > 0 {
            let (hb, hp) = try_lane_read_locked(index, entry.header_blk, PG_BUF_EXCL as i32)?;
            let _guard = LockedBuf::new(hb, hp);
            try_xlog_edit_one(index, hb, 0, |wp| {
                let hd = &mut *lane_hdr_ptr(wp);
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
