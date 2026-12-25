//! Dead-posting table scan/refresh, single-doc deletion, bulkdelete, and live-doc export.

use crate::r3_bm25_ffi::status::status_ok;
use crate::st_try;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::pg::BLCKSZ;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25_simd::SiftGrp;
use crate::flip1_bm25::SiftTermInfo;

use crate::r3_bm25_ffi::host::{
    check_interrupts, r3_host_mcxt_current, r3_host_mcxt_delete, r3_host_mcxt_reset,
};
use crate::r3_bm25_ffi::seg_abi::{
    CItemPointerData, CSiftDocChunk, CSiftLive, CSiftLive2Dead, CSiftLive2HeaderData,
    CSiftLive2RegionData, CSiftScoreRef, CSiftSegment, SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES,
    SIFT_SEG_DIRTY, SIFT_SEGFMT_LIVEROWS, live2_dirty_start, r3_seg_bump_dead_windows,
    r3_seg_call_bulkdelete_cb, r3_seg_cur_peek_gid, r3_seg_cur_seek, r3_seg_dict_scan,
    r3_seg_doc_field_dl, r3_seg_grp_and_count, r3_seg_live_copy, r3_seg_live_ndead,
    r3_seg_live2_header, r3_seg_live2_set_dead, r3_seg_maint_budget, r3_seg_post_cursor,
    r3_seg_post_open, r3_seg_refresh_bounds, r3_seg_sr_release, r3_seg_sr_unlock, seg_live_of,
    sift_block_sb, sift_key_block,
};
use crate::r3_bm25_ffi::segment::{
    docmap_rs, docref_rs, load_sb_rs, seg_corrupt, seg_docs_next_rs, seg_docs_rs, seg_page_rs,
};

use super::core::{
    SIFT_DEAD_RECOUNT_PCT, delete_bits2, delete_ranks, grp_row, live2_rows_rs, live2_rs,
    seg_page_live_rs,
};
use super::ffi::sift_rs_r3_seg_live_rank;

/* ---- Dead-posting table scan (`count_dead` / `sift_seg_refresh_dead`) ---- */

struct DeadGroup {
    sb: u32,
    rows: SiftGrp,
    buf: Vec<u64>,
}

struct DeadScanCtx {
    seg: *mut CSiftSegment,
    termcx: *mut c_void,
    groups: Vec<DeadGroup>,
    prev_counts: Vec<u32>,
    next_counts: Vec<u32>,
    has_prev: bool,
    is_last: bool,
    slot: u32,
    nslots: u32,
    put: unsafe fn(*mut c_void, u32, u32, *mut SiftErrBuf) -> Result<(), SiftStatus>,
    put_arg: *mut c_void,
    err: *mut SiftErrBuf,
    status: SiftStatus,
}

unsafe extern "C" fn dead_term_cb(
    arg: *mut c_void,
    _term: *const u8,
    _len: c_int,
    info: *const SiftTermInfo,
) -> bool {
    // SAFETY: `arg` points to `DeadScanCtx` on the stack of `scan_dead_rs`.
    unsafe {
        let ds = &mut *arg.cast::<DeadScanCtx>();
        if ds.status != SiftStatus::Ok {
            return false;
        }
        let seg = &mut *ds.seg;
        let info_ref = &*info;
        if info_ref.slot < 0 {
            return true;
        }
        if (info_ref.slot as u32) != ds.slot || ds.slot >= ds.nslots {
            ds.status = seg_corrupt(seg, c"Unexpected term slot in dictionary.", ds.err);
            return false;
        }
        let mut n = 0u32;
        if !ds.groups.is_empty() {
            let mut pc: *mut c_void = ptr::null_mut();
            let st = r3_seg_post_open(seg, info, ds.termcx, false, &raw mut pc, ds.err);
            if st != SiftStatus::Ok {
                ds.status = st;
                return false;
            }
            let cur = r3_seg_post_cursor(pc);
            let (sb_lo, sb_hi) = ((*seg.hdr).sb_lo, (*seg.hdr).sb_hi);
            let mut i = 0usize;
            while i < ds.groups.len() {
                let dsb = ds.groups[i].sb;
                let mut pg = 0u32;
                let st = r3_seg_cur_peek_gid(cur, dsb, &raw mut pg, ds.err);
                if st != SiftStatus::Ok {
                    ds.status = st;
                    return false;
                }
                if pg == u32::MAX {
                    break;
                }
                if pg < sb_lo || pg > sb_hi {
                    ds.status = seg_corrupt(
                        seg,
                        c"A posting lies outside the segment superblock range.",
                        ds.err,
                    );
                    return false;
                }
                if pg == dsb {
                    let mut g: *const SiftGrp = ptr::null();
                    let st = r3_seg_cur_seek(cur, pg, &raw mut g, ds.err);
                    if st != SiftStatus::Ok {
                        ds.status = st;
                        return false;
                    }
                    r3_seg_sr_unlock(&raw mut seg.sr);
                    n += r3_seg_grp_and_count(g, &raw const ds.groups[i].rows);
                    i += 1;
                } else {
                    let tail = &ds.groups[i + 1..];
                    i += 1 + tail.partition_point(|dg| dg.sb < pg);
                }
            }
        }
        r3_seg_sr_release(&raw mut seg.sr);
        if ds.has_prev {
            n += ds.prev_counts[ds.slot as usize];
        }
        if !ds.is_last {
            ds.next_counts.push(n);
        } else if let Err(st) = (ds.put)(ds.put_arg, ds.slot, n, ds.err) {
            ds.status = st;
            return false;
        }
        ds.slot += 1;
        r3_host_mcxt_reset(ds.termcx);
        if let Err(st) = check_interrupts(ds.err) {
            ds.status = st;
            return false;
        }
        true
    }
}

unsafe fn dead_window_rs(ds: &mut DeadScanCtx, last: bool) -> Result<(), SiftStatus> {
    ds.slot = 0;
    ds.is_last = last;
    ds.next_counts.clear();
    // SAFETY: `ds.seg` is valid and `dead_term_cb` never longjmps.
    unsafe {
        let seg = &mut *ds.seg;
        let st = r3_seg_dict_scan(
            seg.dict,
            dead_term_cb,
            (ds as *mut DeadScanCtx).cast(),
            ds.err,
        );
        if ds.status != SiftStatus::Ok {
            return Err(ds.status);
        }
        if st != SiftStatus::Ok {
            return Err(st);
        }
        if ds.slot != ds.nslots {
            return Err(seg_corrupt(
                seg,
                c"Dictionary slot count does not match dead table.",
                ds.err,
            ));
        }
        if !last {
            core::mem::swap(&mut ds.prev_counts, &mut ds.next_counts);
            ds.has_prev = true;
        } else {
            ds.prev_counts.clear();
            ds.has_prev = false;
        }
        if !ds.groups.is_empty() {
            r3_seg_bump_dead_windows();
        }
    }
    Ok(())
}

unsafe fn scan_dead_rs(
    seg: &mut CSiftSegment,
    h: &CSiftLive2HeaderData,
    put: unsafe fn(*mut c_void, u32, u32, *mut SiftErrBuf) -> Result<(), SiftStatus>,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `seg` and `h` are valid.
    unsafe {
        let l = seg_live_of(seg);
        let dm = &mut *docmap_rs(seg, err)?;
        let cx = crate::r3_bm25_ffi::host::host_mcxt_create(
            r3_host_mcxt_current(),
            c"sift dead postings",
            false,
            err,
        )?;
        let termcx = match crate::r3_bm25_ffi::host::host_mcxt_create(
            cx,
            c"sift dead postings term",
            false,
            err,
        ) {
            Ok(t) => t,
            Err(st) => {
                r3_host_mcxt_delete(cx);
                return Err(st);
            }
        };
        let budget = r3_seg_maint_budget() / 2;
        let mut ds = DeadScanCtx {
            seg,
            termcx,
            groups: Vec::new(),
            prev_counts: Vec::new(),
            next_counts: Vec::new(),
            has_prev: false,
            is_last: false,
            slot: 0,
            nslots: h.nslots,
            put,
            put_arg: arg,
            err,
            status: SiftStatus::Ok,
        };
        let res = (|| -> Result<(), SiftStatus> {
            (*live2_rs(seg, err)?).rok = false;
            let mut window_bytes = 0usize;
            let mut dirty_page = u32::MAX;
            let mut dirty = [0u8; BLCKSZ];
            let sb_lo = (*seg.hdr).sb_lo;
            for i in 0..i64::from(dm.nsb) {
                let sb = docref_rs(seg, dm, i as u32, err)?.sb;
                let byte = (sb - sb_lo) / 8;
                let base = (byte / (BLCKSZ as u32)) * (BLCKSZ as u32);
                if base != dirty_page {
                    let nbytes = (BLCKSZ as u32).min(h.nsb.div_ceil(8) - base) as usize;
                    status_ok(r3_seg_live_copy(
                        &raw const l,
                        live2_dirty_start(h) + u64::from(base),
                        nbytes,
                        dirty.as_mut_ptr(),
                        err,
                    ))?;
                    dirty_page = base;
                }
                if (dirty[(byte - base) as usize] & (1u8 << ((sb - sb_lo) % 8))) == 0 {
                    continue;
                }
                if window_bytes >= budget && !ds.groups.is_empty() {
                    dead_window_rs(&mut ds, false)?;
                    ds.groups.clear();
                    window_bytes = 0;
                }
                load_sb_rs(seg, dm, i, err)?;
                let rows_ptr = live2_rows_rs(seg, sb, err)?;
                if rows_ptr.is_null() || (&(*rows_ptr).pages)[..SIFT_PAGEMASK_WORDS] != dm.pagemask
                {
                    return Err(seg_corrupt(
                        seg,
                        c"The live rows of SB are not those of its pages.",
                        err,
                    ));
                }
                let rows = &*rows_ptr;
                let nw = (rows.w / 8) as usize;
                let np = dm.np as usize;
                let mut buf = vec![0u64; np * nw];
                let r_u64 = rows.off.cast::<u64>();
                for k in 0..np {
                    for wd in 0..SIFT_OFFMASK_WORDS {
                        let om = *dm.om.add(k * SIFT_OFFMASK_WORDS + wd);
                        if wd >= nw {
                            if om != 0 {
                                return Err(seg_corrupt(
                                    seg,
                                    c"The live rows of SB are narrower than its docs.",
                                    err,
                                ));
                            }
                            continue;
                        }
                        buf[k * nw + wd] = om & !*r_u64.add(k * nw + wd);
                    }
                }
                let g = SiftGrp {
                    gid: sb,
                    w: rows.w,
                    pages: rows.pages,
                    off: buf.as_ptr().cast(),
                    base: 0,
                    n: 0,
                };
                window_bytes += np * (rows.w as usize) + size_of::<DeadGroup>();
                ds.groups.push(DeadGroup { sb, rows: g, buf });
                // Re-point `rows.off` after push only if Vec moved? No: `buf` heap pointer is stable!
                let _ = ds.groups.last().map(|dg| dg.buf.as_ptr());
                r3_seg_sr_release(&raw mut seg.sr);
                check_interrupts(err)?;
            }
            dead_window_rs(&mut ds, true)?;
            (*live2_rs(seg, err)?).rok = false;
            r3_seg_sr_release(&raw mut seg.sr);
            Ok(())
        })();
        r3_host_mcxt_delete(cx);
        res
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_seg_delete_key(
    seg: *mut CSiftSegment,
    key: u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        let s = &mut *seg;
        if s.fmt >= SIFT_SEGFMT_LIVEROWS {
            let blk = sift_key_block(key);
            let page = (blk as usize) & (SIFT_SB_PAGES - 1);
            let off = (key & 0xFFFF) as i32 - 1;
            let mut dc = core::mem::zeroed::<CSiftDocChunk>();
            let ok = match seg_docs_rs(s, sift_block_sb(blk), &mut dc, err) {
                Ok(b) => b,
                Err(st) => return st,
            };
            if !ok || ((dc.pagemask[page / 64] >> (page % 64)) & 1) == 0 {
                *out = false;
                return SiftStatus::Ok;
            }
            let rows_ptr = match live2_rows_rs(s, dc.sb, err) {
                Ok(p) => p,
                Err(st) => return st,
            };
            let row = if rows_ptr.is_null() {
                ptr::null()
            } else {
                grp_row(&*rows_ptr, page).cast::<u64>()
            };
            if row.is_null()
                || off < 0
                || (off as usize) / 64 >= ((*rows_ptr).w / 8) as usize
                || ((*row.add((off as usize) / 64) >> ((off as usize) % 64)) & 1) == 0
            {
                *out = false;
                return SiftStatus::Ok;
            }
            let mut present = [0u64; SIFT_OFFMASK_WORDS];
            let mut dl: *const u16 = ptr::null();
            if let Err(st) = seg_page_rs(s, &dc, page, present.as_mut_ptr(), &raw mut dl, err) {
                return st;
            }
            let rstart = match live2_rs(s, err) {
                Ok(l2) => (*l2).rstart,
                Err(st) => return st,
            };
            let row_off = row.cast::<u8>().offset_from((*rows_ptr).off) as u64;
            let bit =
                (rstart + size_of::<CSiftLive2RegionData>() as u64 + row_off) * 8 + (off as u64);
            let mut dead = CSiftLive2Dead {
                dl: u64::from(*dl.add(off as usize)),
                fdl: [0; 14],
            };
            let mut nfields = 0;
            st_try!(crate::r3_bm25_ffi::segment::sift_rs_r3_seg_nfields(
                s,
                &raw mut nfields,
                err
            ));
            for f in 0..(nfields as usize) {
                let mut fdl_v = 0u16;
                st_try!(r3_seg_doc_field_dl(
                    s,
                    &raw const dc,
                    page as c_int,
                    off,
                    ptr::null(),
                    0,
                    f as c_int,
                    &raw mut fdl_v,
                    err,
                ));
                dead.fdl[f] = u64::from(fdl_v);
            }
            if let Err(st) = delete_bits2(s, dc.sb, &raw const bit, 1, &mut dead, err) {
                return st;
            }
            *out = true;
            return SiftStatus::Ok;
        }
        let mut rank = -1i64;
        let st = sift_rs_r3_seg_live_rank(s, key, &raw mut rank, err);
        crate::try_status!(st);
        if rank < 0 {
            *out = false;
            return SiftStatus::Ok;
        }
        let r_u64 = rank as u64;
        if let Err(st) = delete_ranks(
            s,
            sift_block_sb(sift_key_block(key)),
            &raw const r_u64,
            1,
            err,
        ) {
            return st;
        }
        *out = true;
    }
    SiftStatus::Ok
}

unsafe fn save_dead_count(
    arg: *mut c_void,
    slot: u32,
    count: u32,
    _err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `arg` points to caller's `uint32 *dead` array.
    unsafe { *arg.cast::<u32>().add(slot as usize) = count };
    Ok(())
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_count_dead(
    seg: *mut CSiftSegment,
    h: *const CSiftLive2HeaderData,
    dead: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarded to `scan_dead_rs`.
    unsafe {
        scan_dead_rs(&mut *seg, &*h, save_dead_count, dead.cast(), err)
            .err()
            .unwrap_or(SiftStatus::Ok)
    }
}

struct DeadWrite {
    live: CSiftLive,
    header: CSiftLive2HeaderData,
    counts: Vec<u32>,
}

unsafe fn write_dead_count(
    arg: *mut c_void,
    slot: u32,
    count: u32,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `arg` points to `DeadWrite`.
    unsafe {
        let w = &mut *arg.cast::<DeadWrite>();
        let cap = w.counts.len() as u32;
        let n = (slot % cap) + 1;
        w.counts[(n - 1) as usize] = count;
        if n == cap || slot + 1 == w.header.nslots {
            status_ok(r3_seg_live2_set_dead(
                &raw const w.live,
                &raw const w.header,
                slot + 1 - n,
                n,
                w.counts.as_ptr(),
                err,
            ))?;
        }
    }
    Ok(())
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_seg_refresh_dead(
    seg: *mut CSiftSegment,
    rf: *const CSiftScoreRef,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        let s = &mut *seg;
        if s.fmt < SIFT_SEGFMT_LIVEROWS {
            return SiftStatus::Ok;
        }
        st_try!(r3_seg_refresh_bounds(s, rf, err));
        let l = seg_live_of(s);
        let mut h = CSiftLive2HeaderData::default();
        let st = r3_seg_live2_header(&raw const l, &raw mut h, err);
        crate::try_status!(st);
        if h.tbl_ndead == h.ndead {
            return SiftStatus::Ok;
        }
        if u64::from(h.ndead - h.tbl_ndead) * 100 < (*s.hdr).ndocs * SIFT_DEAD_RECOUNT_PCT {
            return SiftStatus::Ok;
        }
        let mut dw = DeadWrite {
            live: l,
            header: h,
            counts: vec![0u32; BLCKSZ],
        };
        if let Err(st) = scan_dead_rs(s, &h, write_dead_count, (&raw mut dw).cast(), err) {
            return st;
        }
        if h.nslots == 0 {
            st_try!(r3_seg_live2_set_dead(
                &raw const l,
                &raw const h,
                0,
                0,
                ptr::null(),
                err
            ));
        }
        r3_seg_sr_release(&raw mut s.sr);
    }
    SiftStatus::Ok
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_seg_bulkdelete(
    seg: *mut CSiftSegment,
    cb: unsafe extern "C" fn(*mut CItemPointerData, *mut c_void) -> bool,
    cbstate: *mut c_void,
    out_removed: *mut i64,
    out_kept: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid `seg`, `cb`, and output pointers.
    unsafe {
        let s = &mut *seg;
        let rows_mode = s.fmt >= SIFT_SEGFMT_LIVEROWS;
        let mut dead: Vec<u64> = Vec::new();
        let mut removed = 0i64;
        let mut kept = 0i64;
        let mut sb = (*s.hdr).sb_lo;
        let sb_hi = (*s.hdr).sb_hi;
        let mut dc = core::mem::zeroed::<CSiftDocChunk>();

        let res = (|| -> Result<(), SiftStatus> {
            while sb <= sb_hi && seg_docs_next_rs(s, sb, &mut dc, err)? {
                let mut sums = CSiftLive2Dead::default();
                dead.clear();
                if rows_mode {
                    let rows_ptr = live2_rows_rs(s, dc.sb, err)?;
                    if rows_ptr.is_null()
                        || (&(*rows_ptr).pages)[..SIFT_PAGEMASK_WORDS] != dc.pagemask
                    {
                        return Err(seg_corrupt(
                            s,
                            c"The live rows of SB are not those of its pages.",
                            err,
                        ));
                    }
                    let rows = &*rows_ptr;
                    let first = ((*live2_rs(s, err)?).rstart
                        + size_of::<CSiftLive2RegionData>() as u64)
                        * 8;
                    let mut nfields = 0;
                    status_ok(crate::r3_bm25_ffi::segment::sift_rs_r3_seg_nfields(
                        s,
                        &raw mut nfields,
                        err,
                    ))?;
                    let mut k = 0usize;
                    for p in 0..SIFT_SB_PAGES {
                        if ((dc.pagemask[p / 64] >> (p % 64)) & 1) == 0 {
                            continue;
                        }
                        let mut present = [0u64; SIFT_OFFMASK_WORDS];
                        let mut dl: *const u16 = ptr::null();
                        seg_page_rs(s, &dc, p, present.as_mut_ptr(), &raw mut dl, err)?;
                        let live = rows.off.add(k * (rows.w as usize)).cast::<u64>();
                        let nw = (rows.w / 8) as usize;
                        for (wd, &pm) in present.iter().enumerate().take(SIFT_OFFMASK_WORDS) {
                            let lw = if wd < nw { *live.add(wd) } else { 0 };
                            let mut m = pm & lw;
                            while m != 0 {
                                let o = wd * 64 + m.trailing_zeros() as usize;
                                let mut tid = CItemPointerData::new(
                                    dc.sb * (SIFT_SB_PAGES as u32) + (p as u32),
                                    (o + 1) as u16,
                                );
                                let mut is_dead = false;
                                status_ok(r3_seg_call_bulkdelete_cb(
                                    cb,
                                    &raw mut tid,
                                    cbstate,
                                    &raw mut is_dead,
                                    err,
                                ))?;
                                if is_dead {
                                    dead.push(
                                        first + (k as u64) * u64::from(rows.w) * 8 + (o as u64),
                                    );
                                    sums.dl += u64::from(*dl.add(o));
                                    for f in 0..(nfields as usize) {
                                        let mut fv = 0u16;
                                        status_ok(r3_seg_doc_field_dl(
                                            s,
                                            &raw const dc,
                                            p as c_int,
                                            o as c_int,
                                            ptr::null(),
                                            0,
                                            f as c_int,
                                            &raw mut fv,
                                            err,
                                        ))?;
                                        sums.fdl[f] += u64::from(fv);
                                    }
                                } else {
                                    kept += 1;
                                }
                                m &= m - 1;
                            }
                        }
                        k += 1;
                    }
                    if !dead.is_empty() {
                        delete_bits2(s, dc.sb, dead.as_ptr(), dead.len() as c_int, &mut sums, err)?;
                    }
                } else {
                    let dm = docmap_rs(s, err)?;
                    for p in 0..SIFT_SB_PAGES {
                        if ((dc.pagemask[p / 64] >> (p % 64)) & 1) == 0 {
                            continue;
                        }
                        let mut present = [0u64; SIFT_OFFMASK_WORDS];
                        let mut live = [0u64; SIFT_OFFMASK_WORDS];
                        seg_page_rs(s, &dc, p, present.as_mut_ptr(), ptr::null_mut(), err)?;
                        seg_page_live_rs(s, &dc, p, live.as_mut_ptr(), err)?;
                        let mut r = dc.rank_base + u64::from((*(*dm).ix).before[p]);
                        for wd in 0..SIFT_OFFMASK_WORDS {
                            let mut m = present[wd];
                            while m != 0 {
                                let low = m & m.wrapping_neg();
                                if (live[wd] & low) != 0 {
                                    let mut tid = CItemPointerData::new(
                                        dc.sb * (SIFT_SB_PAGES as u32) + (p as u32),
                                        (wd * 64 + m.trailing_zeros() as usize + 1) as u16,
                                    );
                                    let mut is_dead = false;
                                    status_ok(r3_seg_call_bulkdelete_cb(
                                        cb,
                                        &raw mut tid,
                                        cbstate,
                                        &raw mut is_dead,
                                        err,
                                    ))?;
                                    if is_dead {
                                        dead.push(r);
                                    } else {
                                        kept += 1;
                                    }
                                }
                                r += 1;
                                m &= m - 1;
                            }
                        }
                    }
                    if !dead.is_empty() {
                        delete_ranks(s, dc.sb, dead.as_ptr(), dead.len() as c_int, err)?;
                    }
                }
                removed += dead.len() as i64;
                check_interrupts(err)?;
                sb = dc.sb + 1;
            }
            Ok(())
        })();
        r3_seg_sr_release(&raw mut s.sr);
        if let Err(st) = res {
            return st;
        }
        *out_removed = removed;
        *out_kept = kept;
    }
    SiftStatus::Ok
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_seg_live_docs(
    seg: *mut CSiftSegment,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `seg` and `seg.hdr` are valid.
    unsafe {
        let s = &*seg;
        if (s.entry.flags & SIFT_SEG_DIRTY) == 0 {
            *out = (*s.hdr).ndocs;
            return SiftStatus::Ok;
        }
        let l = seg_live_of(s);
        let mut ndead = 0u64;
        st_try!(r3_seg_live_ndead(&raw const l, &raw mut ndead, err));
        *out = (*s.hdr).ndocs - ndead;
    }
    SiftStatus::Ok
}
