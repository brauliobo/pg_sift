//! Format 1 write-buffer lane orchestration and C-ABI entrypoints, replacing
//! `src/host_pg/core_f1_lane_tomb_pg.c`.

pub(crate) mod prelude {
    #![allow(unused_imports)]
    pub(crate) use core::ffi::{CStr, c_char, c_int, c_void};
    pub(crate) use core::mem::size_of;
    pub(crate) use core::ptr;

    pub(crate) use sift_abi::ffi::CItemPointerData;
    pub(crate) use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
    pub(crate) use sift_abi::{SiftErrBuf, SiftStatus};
    pub(crate) use sift_f1_store::dir_substrate::wire::SiftSegKind;

    pub(crate) use crate::f1::consts::SIFT_BLCKSZ;
    pub(crate) use crate::f1::consts::SIFT_LANES;
    pub(crate) use crate::f1::consts::SIFT_PAGE_DATA_OFFSET;
    pub(crate) use crate::f1::lane::lane::{
        CSiftWbufHeaderData, sift_lane_init_header, sift_lane_init_page, sift_lane_npages,
        sift_lane_swap_active, sift_rs_f1_lane_blocks, sift_rs_f1_lane_flag_chains,
    };
    pub(crate) use crate::f1::store::freelist_ops::{
        sift_rs_f1_alloc_extent, sift_rs_f1_alloc_page,
    };
    pub(crate) use crate::f1::store::host::{
        CSiftXlog, MAX_GENERIC_XLOG_PAGES, PG_BUF_COND, PG_BUF_EXCL, PG_BUF_SHARE, PG_ELEVEL_ERROR,
        PG_ELEVEL_WARNING, PG_ERRCODE_FEATURE_NOT_SUPPORTED,
        PG_ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE, PG_ERRCODE_PROGRAM_LIMIT_EXCEEDED,
        SIFT_ACTIVE_LOCK_BLKNO, SIFT_PT_WBUFDATA, SIFT_PT_WBUFHEADER, SIFT_WBUF_SUMMARY_MAGIC,
        SIFT_WBUF_SUMMARY_OFF, SIFT_WBUFPAGE_SEALED, SiftF1PgArgs, UnlockReleaseBuffer,
        buf_page_info, check_interrupts, check_page_rs, lock_buf_op, lock_page, page_set_used,
        pg_op, pg_query, pg_verifymbstr, quote_ident_str, raise_ereport, raise_store_corrupt,
        read_buf_op, rel_name_string, rel_nblocks, unlock_page, xlog_finish, xlog_register,
        xlog_start,
    };
    pub(crate) use crate::f1::store::store::sift_rs_f1_store_new_gen;
    pub(crate) use crate::f1::store::store_ops::{
        CSiftDirChange, CSiftDirSnapshot, dir_read_rs, dir_update_rs, sift_dir_free,
    };
    pub(crate) use crate::f1::store::types::CSiftSegEntry;
    pub(crate) use crate::r3_core_ffi::ops_inspect::sift_warn_due;
    pub(crate) use crate::r3_core_ffi::pg_rs_call;
}
#[allow(unused_imports)]
use self::prelude::*;

#[allow(unused_imports)]
pub(crate) use crate::f1::lane::write::open_tail_page;
#[allow(unused_imports)]
pub(crate) use crate::f1::lane::write::{
    f1lt_lane_blocks_rs, f1lt_lane_refresh_rs, f1lt_lane_verify_cb_rs, f1lt_seal_open_rs,
    lane_flag_sealed_rs, lane_grow_rs, lane_link_rs, lane_lock_tail_rs, sift_lane_alter_refuse,
    sift_lane_grow, sift_lane_link, sift_lane_lock_tail, sift_lane_read_header,
    sift_lane_read_locked,
};

pub(crate) const SIFT_WARN_BUFFER_OPEN: u32 = 1;
pub(crate) use crate::abi::consts::SIFT_META_FAILURES_MASK;
pub(crate) const SIFT_MAINT_ERRMSG_LEN: usize = 192;
pub(crate) use crate::f1::consts::SIFT_META_OFF_ANALYZER_HASH;
pub(crate) use crate::f1::consts::SIFT_META_OFF_FLAGS;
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
pub(crate) unsafe fn lane_hdr_ptr(page: *mut u8) -> *mut CSiftWbufHeaderData {
    // SAFETY: `SiftPageGetData(page)` is at `SIFT_PAGE_DATA_OFFSET`.
    unsafe { page.add(SIFT_PAGE_DATA_OFFSET).cast() }
}

#[inline]
pub(crate) unsafe fn lane_head_ptr(page: *mut u8) -> *mut CSiftLanePageHead {
    // SAFETY: `SiftPageGetData(page)` is at `SIFT_PAGE_DATA_OFFSET`.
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

pub(crate) fn lane_read_locked_rs(
    index: *mut c_void,
    blk: u32,
    mode: i32,
    buf_out: &mut i32,
    page_out: &mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut cond = false;
    read_buf_op(
        index,
        blk,
        0,
        INVALID_BUFFER,
        mode as u32,
        buf_out,
        page_out,
        &mut cond,
        err,
    )
}

pub(crate) fn lane_read_header_rs(
    index: *mut c_void,
    e: &CSiftSegEntry,
    hdr_out: &mut CSiftWbufHeaderData,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut buf = INVALID_BUFFER;
    let mut page = ptr::null_mut();
    crate::r3_core_ffi::st_try!(lane_read_locked_rs(
        index,
        e.header_blk,
        PG_BUF_SHARE as i32,
        &mut buf,
        &mut page,
        err,
    ));
    let st = check_page_rs(index, buf, SIFT_PT_WBUFHEADER, e.generation, err);
    if !st.is_ok() {
        // SAFETY: `buf` is locked and pinned.
        unsafe { UnlockReleaseBuffer(buf) };
        return st;
    }
    // SAFETY: `page` is a valid checked WBUFHEADER page.
    *hdr_out = unsafe { *lane_hdr_ptr(page) };
    // SAFETY: `buf` is locked and pinned.
    unsafe { UnlockReleaseBuffer(buf) };
    SiftStatus::Ok
}

pub(crate) fn lane_copy_page_rs(
    index: *mut c_void,
    generation: u64,
    blk: u32,
    dst: *mut u8,
    hdrsize: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (buf, page) = match crate::f1::store::host::read_checked_buf(
        index,
        blk,
        PG_BUF_SHARE,
        SIFT_PT_WBUFDATA,
        generation,
        err,
    ) {
        Ok(v) => v,
        Err(st) => return st,
    };
    let used = buf_page_info(buf).used as usize;
    // SAFETY: `page` and `dst` are valid BLCKSZ page buffers.
    unsafe { ptr::copy_nonoverlapping(page, dst, SIFT_BLCKSZ) };
    // SAFETY: `buf` is locked and pinned.
    unsafe { UnlockReleaseBuffer(buf) };
    if used < hdrsize {
        let msg = format!("Write buffer block {blk} of segment {generation} is truncated.");
        return raise_store_corrupt(index, &msg, err);
    }
    SiftStatus::Ok
}

pub(crate) fn f1lt_read_next_blk_rs(
    index: *mut c_void,
    blk: u32,
    generation: u64,
    next_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (buf, page) = match crate::f1::store::host::read_checked_buf(
        index,
        blk,
        PG_BUF_SHARE,
        SIFT_PT_WBUFDATA,
        generation,
        err,
    ) {
        Ok(v) => v,
        Err(st) => return st,
    };
    // SAFETY: `page` is a valid checked WBUFDATA page.
    *next_out = unsafe { (*lane_head_ptr(page)).next };
    // SAFETY: `buf` is locked and pinned.
    unsafe { UnlockReleaseBuffer(buf) };
    SiftStatus::Ok
}
pub(crate) unsafe fn f1lt_lane_iter_copy_rs(
    index: *mut c_void,
    e: *const CSiftSegEntry,
    blk: u32,
    hdrsize: usize,
    dst: *mut u8,
    skip: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool>,
    skip_arg: *mut c_void,
    skipped_out: *mut bool,
    next_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides a valid `CSiftSegEntry`.
    let seg = unsafe { *e };
    if let Some(skip_fn) = skip {
        let (buf, page) = match crate::f1::store::host::read_checked_buf(
            index,
            blk,
            PG_BUF_SHARE,
            SIFT_PT_WBUFDATA,
            seg.generation,
            err,
        ) {
            Ok(v) => v,
            Err(st) => return st,
        };
        let mut a = SiftF1PgArgs::default();
        a.n[0] = 0;
        a.p[0] = skip_fn as *mut c_void;
        a.p[1] = skip_arg;
        a.p[2] = page.cast();
        let st = pg_op(12, &mut a, err);
        if !st.is_ok() {
            // SAFETY: `buf` is locked and pinned.
            unsafe { UnlockReleaseBuffer(buf) };
            return st;
        }
        let skipped = a.b[0];
        let used = buf_page_info(buf).used as usize;
        let copy_len = if skipped {
            SIFT_PAGE_DATA_OFFSET + hdrsize
        } else {
            SIFT_BLCKSZ
        };
        // SAFETY: `dst` holds BLCKSZ bytes and `copy_len <= SIFT_BLCKSZ`.
        unsafe {
            ptr::copy_nonoverlapping(page, dst, copy_len);
            UnlockReleaseBuffer(buf);
            if !skipped_out.is_null() {
                *skipped_out = skipped;
            }
        }
        if used < hdrsize {
            let msg = format!(
                "Write buffer block {blk} of segment {} is truncated.",
                seg.generation
            );
            return raise_store_corrupt(index, &msg, err);
        }
    } else {
        crate::r3_core_ffi::st_try!(lane_copy_page_rs(
            index,
            seg.generation,
            blk,
            dst,
            hdrsize,
            err
        ));
    }
    // SAFETY: `dst` now holds the copied lane page header.
    unsafe {
        if !next_out.is_null() {
            *next_out = (*lane_head_ptr(dst)).next;
        }
    }
    SiftStatus::Ok
}
pub(crate) unsafe fn f1lt_lane_bulkdelete_page_rs(
    index: *mut c_void,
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
    live_added: *mut i64,
    removed_out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 2;
    a.p[0] = collect as *mut c_void;
    a.p[1] = arg;
    a.p[2] = scratch.cast();
    a.p[3] = offs.cast();
    a.p[4] = tids.cast();
    crate::r3_core_ffi::st_try!(pg_op(12, &mut a, err));
    let n = a.i[0] as usize;
    let mut ndead = 0usize;
    let mut live = 0i64;
    for k in 0..n {
        let mut cba = SiftF1PgArgs::default();
        cba.n[0] = 3;
        cba.p[0] = cb as *mut c_void;
        // SAFETY: `k < n`, within caller's `tids` buffer.
        cba.p[1] = unsafe { tids.add(k) }.cast();
        cba.p[2] = cbstate;
        crate::r3_core_ffi::st_try!(pg_op(12, &mut cba, err));
        if cba.b[0] {
            // SAFETY: `ndead <= k < n`, within caller's `offs` buffer.
            unsafe { *offs.add(ndead) = *offs.add(k) };
            ndead += 1;
        } else {
            live += 1;
        }
    }
    if ndead > 0 {
        let mut buf = INVALID_BUFFER;
        let mut _pg = ptr::null_mut();
        crate::r3_core_ffi::st_try!(lane_read_locked_rs(
            index,
            blk,
            PG_BUF_EXCL as i32,
            &mut buf,
            &mut _pg,
            err
        ));
        let mut xs = CSiftXlog::default();
        let mut wp = ptr::null_mut();
        let mut st = xlog_start(index, &mut xs, err);
        if st.is_ok() {
            st = xlog_register(&mut xs, buf, 0, &mut wp, err);
        }
        if !st.is_ok() {
            unsafe { UnlockReleaseBuffer(buf) };
            return st;
        }
        for k in 0..ndead {
            let mut fa = SiftF1PgArgs::default();
            fa.n[0] = 4;
            fa.p[0] = flag as *mut c_void;
            fa.p[1] = wp.cast();
            // SAFETY: `k < ndead`.
            fa.u[0] = unsafe { *offs.add(k) } as u64;
            let st = pg_op(12, &mut fa, err);
            if !st.is_ok() {
                // SAFETY: `buf` is locked and pinned.
                unsafe { UnlockReleaseBuffer(buf) };
                return st;
            }
        }
        let st = xlog_finish(&mut xs, err);
        // SAFETY: `buf` is locked and pinned.
        unsafe { UnlockReleaseBuffer(buf) };
        if !st.is_ok() {
            return st;
        }
    }
    // SAFETY: caller provides writable output pointers.
    unsafe {
        *live_added = live;
        *removed_out = ndead as i64;
    }
    SiftStatus::Ok
}

pub(crate) fn lane_step_rs(
    index: *mut c_void,
    generation: u64,
    steps: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::r3_core_ffi::st_try!(check_interrupts(err));
    *steps = steps.wrapping_add(1);
    if *steps > 1024 {
        let mut nblks = 0u32;
        crate::r3_core_ffi::st_try!(rel_nblocks(index, &mut nblks, err));
        if *steps > nblks {
            let msg = format!("A lane of write buffer {generation} is a cycle.");
            return raise_store_corrupt(index, &msg, err);
        }
    }
    SiftStatus::Ok
}

pub(crate) fn links_to_rs(
    index: *mut c_void,
    generation: u64,
    mut blk: u32,
    stop: u32,
    last: &mut u32,
    count_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut n = 0u32;
    let mut steps = 0u32;
    *last = blk;
    while blk != stop {
        crate::r3_core_ffi::st_try!(lane_step_rs(index, generation, &mut steps, err));
        let mut next = INVALID_BLOCK_NUMBER;
        crate::r3_core_ffi::st_try!(f1lt_read_next_blk_rs(
            index, blk, generation, &mut next, err
        ));
        blk = next;
        if blk == INVALID_BLOCK_NUMBER {
            break;
        }
        n += 1;
        *last = blk;
    }
    *count_out = n;
    SiftStatus::Ok
}

pub(crate) fn find_kind(snap: *const CSiftDirSnapshot, kind: u8) -> Option<CSiftSegEntry> {
    // SAFETY: `snap` is a valid `CSiftDirSnapshot`.
    let segs = unsafe { (*snap).segs_slice() };
    segs.iter().copied().find(|s| s.kind == kind)
}

pub(crate) fn last_failure_str(snap: *const CSiftDirSnapshot) -> Option<String> {
    // SAFETY: `snap` is a valid `CSiftDirSnapshot` with 704-byte meta prefix.
    let meta = unsafe { &(*snap).meta };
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
    // SAFETY: `msg` is NUL-terminated and valid for `len` bytes.
    if unsafe { pg_verifymbstr(msg.as_ptr().cast(), len as c_int, true) } {
        Some(String::from_utf8_lossy(&msg[..len]).into_owned())
    } else {
        None
    }
}

pub(crate) unsafe extern "C" fn swap_active_cb(
    _m: *mut c_void,
    d: *mut c_void,
    _x: *mut c_void,
    a: *mut c_void,
) {
    // SAFETY: `a` points to a valid `LaneSwapArg`; `d` is a `SiftDirectoryData`.
    unsafe {
        let s = &*(a.cast::<LaneSwapArg>());
        sift_lane_swap_active(d.cast(), s.sealed, &s.fresh);
    }
}

pub(crate) unsafe extern "C" fn open_first_cb(
    m: *mut c_void,
    d: *mut c_void,
    x: *mut c_void,
    a: *mut c_void,
) {
    // SAFETY: `m` is `SiftMetaPageData`, `d` is `SiftDirectoryData`, `a` is `LaneSwapArg`.
    unsafe {
        let nsegs = ptr::read_unaligned(d.cast::<u8>().add(4).cast::<u16>()) as usize;
        let segs_ptr = d.cast::<u8>().add(8).cast::<CSiftSegEntry>();
        let segs = if nsegs == 0 {
            &[]
        } else {
            core::slice::from_raw_parts(segs_ptr, nsegs)
        };
        if !segs_have_layout(segs) {
            let s = &*(a.cast::<LaneSwapArg>());
            ptr::write_unaligned(
                m.cast::<u8>()
                    .add(SIFT_META_OFF_ANALYZER_HASH)
                    .cast::<u32>(),
                s.hash,
            );
        }
        swap_active_cb(m, d, x, a);
    }
}

pub(crate) fn new_wbuf_seg_rs(
    index: *mut c_void,
    hdrsize: usize,
    format: u16,
    flags: u16,
    out: &mut CSiftSegEntry,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut generation = 0u64;
    // SAFETY: calls Rust `sift_rs_f1_store_new_gen` directly.
    crate::r3_core_ffi::st_try!(unsafe { sift_rs_f1_store_new_gen(index, &mut generation, err) });
    let mut bufs = [INVALID_BUFFER; SIFT_LANES + 1];
    // SAFETY: calls Rust `sift_rs_f1_alloc_page` directly.
    crate::r3_core_ffi::st_try!(unsafe {
        sift_rs_f1_alloc_page(
            index,
            SIFT_PT_WBUFHEADER as u16,
            generation,
            &mut bufs[0],
            err,
        )
    });
    let mut first = INVALID_BLOCK_NUMBER;
    // SAFETY: `bufs[1..]` holds `SIFT_LANES` buffer slots.
    let st = unsafe {
        sift_rs_f1_alloc_extent(
            index,
            SIFT_LANES as u32,
            SIFT_PT_WBUFDATA as u16,
            generation,
            bufs.as_mut_ptr().add(1),
            &mut first,
            err,
        )
    };
    if !st.is_ok() {
        // SAFETY: `bufs[0]` is locked and pinned.
        unsafe { UnlockReleaseBuffer(bufs[0]) };
        return st;
    }
    let hdr_blk = buf_page_info(bufs[0]).blk;
    let mut i = 0usize;
    let mut final_st = SiftStatus::Ok;
    while i <= SIFT_LANES {
        let n = MAX_GENERIC_XLOG_PAGES.min(SIFT_LANES + 1 - i);
        let mut xs = CSiftXlog::default();
        let st = xlog_start(index, &mut xs, err);
        if !st.is_ok() {
            final_st = st;
            break;
        }
        for j in 0..n {
            let mut p = ptr::null_mut();
            let st = xlog_register(&mut xs, bufs[i + j], 0, &mut p, err);
            if !st.is_ok() {
                final_st = st;
                break;
            }
            if i + j == 0 {
                // SAFETY: `p` is a registered WBUFHEADER working copy.
                unsafe {
                    sift_lane_init_header(p, generation, first, SIFT_LANES as c_int);
                    if flags == 0 {
                        let sum = CSiftWbufSummaryData {
                            magic: SIFT_WBUF_SUMMARY_MAGIC,
                            flags: 0,
                            ndocs: 0,
                            sum_dl: 0,
                        };
                        ptr::copy_nonoverlapping(
                            ptr::from_ref(&sum).cast::<u8>(),
                            p.add(SIFT_PAGE_DATA_OFFSET + SIFT_WBUF_SUMMARY_OFF),
                            size_of::<CSiftWbufSummaryData>(),
                        );
                        page_set_used(
                            p,
                            (SIFT_WBUF_SUMMARY_OFF + size_of::<CSiftWbufSummaryData>()) as u32,
                        );
                    }
                }
            } else {
                // SAFETY: `p` is a registered WBUFDATA working copy.
                unsafe { sift_lane_init_page(p, hdrsize) };
            }
        }
        if !final_st.is_ok() {
            break;
        }
        let st = xlog_finish(&mut xs, err);
        if !st.is_ok() {
            final_st = st;
            break;
        }
        i += MAX_GENERIC_XLOG_PAGES;
    }
    for &b in &bufs {
        if b != INVALID_BUFFER {
            // SAFETY: every allocated buffer is locked and pinned.
            unsafe { UnlockReleaseBuffer(b) };
        }
    }
    if final_st.is_ok() {
        *out = CSiftSegEntry {
            generation,
            kind: SiftSegKind::WbufOpen as u8,
            format: format as u8,
            flags,
            header_blk: hdr_blk,
            ..CSiftSegEntry::default()
        };
    }
    final_st
}

pub(crate) fn f1lt_flag_chains_rs(
    index: *mut c_void,
    entry: &CSiftSegEntry,
    whole: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut hdr = CSiftWbufHeaderData::default();
    crate::r3_core_ffi::st_try!(lane_read_header_rs(index, entry, &mut hdr, err));
    for l in 0..SIFT_LANES {
        let mut blk = if whole {
            hdr.lanes[l].head
        } else {
            hdr.lanes[l].tail
        };
        let mut steps = 0u32;
        while blk != INVALID_BLOCK_NUMBER {
            crate::r3_core_ffi::st_try!(lane_step_rs(index, entry.generation, &mut steps, err));
            let mut b = INVALID_BUFFER;
            let mut p = ptr::null_mut();
            match crate::f1::store::host::read_checked_buf(
                index,
                blk,
                PG_BUF_EXCL,
                SIFT_PT_WBUFDATA,
                entry.generation,
                err,
            ) {
                Ok((nb, np)) => {
                    b = nb;
                    p = np;
                }
                Err(st) => return st,
            }
            // SAFETY: `p` is a checked WBUFDATA page.
            let head = unsafe { *lane_head_ptr(p) };
            blk = head.next;
            if (whole || blk == INVALID_BLOCK_NUMBER) && (head.flags & SIFT_WBUFPAGE_SEALED) == 0 {
                let st = crate::f1::store::host::xlog_edit_one(index, b, 0, err, |wp| {
                    // SAFETY: `wp` is registered working copy.
                    unsafe { (*lane_head_ptr(wp)).flags |= SIFT_WBUFPAGE_SEALED };
                });
                if !st.is_ok() {
                    unsafe { UnlockReleaseBuffer(b) };
                    return st;
                }
            }
            // SAFETY: `b` is locked and pinned.
            unsafe { UnlockReleaseBuffer(b) };
        }
    }
    crate::r3_core_ffi::st_try!(lane_read_header_rs(index, entry, &mut hdr, err));
    let mut last = [INVALID_BLOCK_NUMBER; SIFT_LANES];
    let mut more = [0u32; SIFT_LANES];
    let mut lag = 0u32;
    for l in 0..SIFT_LANES {
        if hdr.lanes[l].tail != INVALID_BLOCK_NUMBER {
            crate::r3_core_ffi::st_try!(links_to_rs(
                index,
                entry.generation,
                hdr.lanes[l].tail,
                INVALID_BLOCK_NUMBER,
                &mut last[l],
                &mut more[l],
                err,
            ));
            lag += more[l];
        }
    }
    if lag > 0 {
        let mut hb = INVALID_BUFFER;
        let mut _hp = ptr::null_mut();
        crate::r3_core_ffi::st_try!(lane_read_locked_rs(
            index,
            entry.header_blk,
            PG_BUF_EXCL as i32,
            &mut hb,
            &mut _hp,
            err,
        ));
        let st = crate::f1::store::host::xlog_edit_one(index, hb, 0, err, |wp| {
            // SAFETY: `wp` is registered WBUFHEADER working copy.
            unsafe {
                let hd = &mut *lane_hdr_ptr(wp);
                for l in 0..SIFT_LANES {
                    if more[l] > 0 && hd.lanes[l].tail == hdr.lanes[l].tail {
                        hd.lanes[l].tail = last[l];
                        hd.lanes[l].npages += more[l];
                    }
                }
            }
        });
        // SAFETY: `hb` is locked and pinned.
        unsafe { UnlockReleaseBuffer(hb) };
        if !st.is_ok() {
            return st;
        }
    }
    SiftStatus::Ok
}
