//! Liveness query C-ABI entrypoints (`live2`, `seg_live_*`, `seg_lookup`, `seg_term_*`).

use crate::r3_bm25_ffi::status::status_ok;
use crate::st_try;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25_simd::SiftGrp;
use crate::flip1_bm25::SiftTermInfo;

use crate::r3_bm25_ffi::host::{r3_host_mcxt_create, r3_host_mcxt_current, r3_host_mcxt_delete};
use crate::r3_bm25_ffi::seg_abi::{
    CLive2, CSiftDocChunk, CSiftLive2HeaderData, CSiftSegment, SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES,
    SIFT_SEG_DIRTY, SIFT_SEGFMT_LIVEROWS, pc64, r3_seg_cur_next, r3_seg_dict_lookup,
    r3_seg_live_cursor_new, r3_seg_live2_header, r3_seg_post_cursor, r3_seg_post_open,
    r3_seg_sr_release, seg_live_of, sift_block_sb, sift_key_block,
};
use crate::r3_bm25_ffi::segment::{docmap_rs, seg_docs_rs, seg_page_rs, seg_sb_dirty_rs};

use super::core::{
    live2_key, live2_mask, live2_rows_rs, live2_rs, seg_live_count_rs, seg_live_rows_rs,
    seg_live_totals_rs, seg_page_live_rs, seg_page_mask_live_rs, seg_term_stats_rs,
};

/* ---- C-ABI entrypoints ---- */

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_live2(
    seg: *mut CSiftSegment,
    out: *mut *mut CLive2,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarded to `live2_rs`.
    unsafe {
        match live2_rs(&mut *seg, err) {
            Ok(p) => {
                *out = p;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_live2_rows(
    seg: *mut CSiftSegment,
    sb: u32,
    out: *mut *const SiftGrp,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarded to `live2_rows_rs`.
    unsafe {
        match live2_rows_rs(&mut *seg, sb, err) {
            Ok(p) => {
                *out = p;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_seg_page_mask_live(
    seg: *mut CSiftSegment,
    dc: *const CSiftDocChunk,
    page: c_int,
    mask: *mut u64,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarded to `seg_page_mask_live_rs`.
    unsafe {
        match seg_page_mask_live_rs(&mut *seg, &*dc, page as usize, mask, err) {
            Ok(v) => {
                *out = v;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_seg_live_rows(
    seg: *mut CSiftSegment,
    sb: u32,
    legacy: *mut SiftGrp,
    out: *mut *const SiftGrp,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarded to `seg_live_rows_rs`.
    unsafe {
        match seg_live_rows_rs(&mut *seg, sb, legacy, err) {
            Ok(p) => {
                *out = p;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_seg_live_cursor(
    seg: *mut CSiftSegment,
    cx: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates cursor struct creation to `r3_seg_live_cursor_new`.
    unsafe { r3_seg_live_cursor_new(seg, cx, out, err) }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_seg_live_count(
    seg: *mut CSiftSegment,
    g: *const SiftGrp,
    pages: *const u64,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarded to `seg_live_count_rs`.
    unsafe {
        match seg_live_count_rs(&mut *seg, &*g, pages, err) {
            Ok(v) => {
                *out = v;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_seg_live_mask(
    seg: *mut CSiftSegment,
    sb: u32,
    page: c_int,
    mask: *mut u64,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `seg` and `mask` are valid.
    unsafe {
        let s = &mut *seg;
        if s.fmt >= SIFT_SEGFMT_LIVEROWS {
            match live2_mask(s, sb, page as usize, mask, err) {
                Ok(v) => {
                    *out = v;
                    return SiftStatus::Ok;
                }
                Err(st) => return st,
            }
        }
        let mut dc = core::mem::zeroed::<CSiftDocChunk>();
        match seg_docs_rs(s, sb, &mut dc, err) {
            Ok(true) => match seg_page_mask_live_rs(s, &dc, page as usize, mask, err) {
                Ok(v) => {
                    *out = v;
                    SiftStatus::Ok
                }
                Err(st) => st,
            },
            Ok(false) => {
                *out = 0;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_seg_page_live(
    seg: *mut CSiftSegment,
    dc: *const CSiftDocChunk,
    page: c_int,
    live: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarded to `seg_page_live_rs`.
    unsafe {
        seg_page_live_rs(&mut *seg, &*dc, page as usize, live, err)
            .err()
            .unwrap_or(SiftStatus::Ok)
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_seg_lookup(
    seg: *mut CSiftSegment,
    term: *const u8,
    len: c_int,
    info: *mut SiftTermInfo,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        let s = &mut *seg;
        let mut found = false;
        let st = r3_seg_dict_lookup(s.dict, term, len, info, &raw mut found, err);
        crate::try_status!(st);
        if !found {
            *out = false;
            return SiftStatus::Ok;
        }
        if (s.entry.flags & SIFT_SEG_DIRTY) != 0
            && let Err(st) = seg_term_stats_rs(s, &mut *info, err)
        {
            return st;
        }
        *out = true;
    }
    SiftStatus::Ok
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_seg_live_totals(
    seg: *mut CSiftSegment,
    ndocs: *mut u64,
    sum_dl: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarded to `seg_live_totals_rs`.
    unsafe {
        seg_live_totals_rs(&mut *seg, ndocs, sum_dl, err)
            .err()
            .unwrap_or(SiftStatus::Ok)
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_seg_live_stable(
    seg: *mut CSiftSegment,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        let s = &mut *seg;
        if (s.entry.flags & SIFT_SEG_DIRTY) == 0 {
            *out = true;
            return SiftStatus::Ok;
        }
        if s.fmt < SIFT_SEGFMT_LIVEROWS {
            *out = false;
            return SiftStatus::Ok;
        }
        let l = seg_live_of(s);
        let mut h = CSiftLive2HeaderData::default();
        let st = r3_seg_live2_header(&raw const l, &raw mut h, err);
        crate::try_status!(st);
        let kept = match live2_rs(s, err) {
            Ok(l2) => (*l2).h,
            Err(st) => return st,
        };
        *out = kept.tbl_ndead == kept.ndead && h.ndead == kept.ndead;
    }
    SiftStatus::Ok
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_seg_key_live(
    seg: *mut CSiftSegment,
    key: u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        let s = &mut *seg;
        if (s.entry.flags & SIFT_SEG_DIRTY) == 0 {
            *out = true;
            return SiftStatus::Ok;
        }
        if s.fmt >= SIFT_SEGFMT_LIVEROWS {
            match live2_key(s, key, err) {
                Ok(b) => {
                    *out = b;
                    return SiftStatus::Ok;
                }
                Err(st) => return st,
            }
        }
        let blk = sift_key_block(key);
        let sb = sift_block_sb(blk);
        let mut dc = core::mem::zeroed::<CSiftDocChunk>();
        match seg_sb_dirty_rs(s, sb, err) {
            Ok(false) => {
                *out = true;
                return SiftStatus::Ok;
            }
            Ok(true) => {}
            Err(st) => return st,
        }
        match seg_docs_rs(s, sb, &mut dc, err) {
            Ok(false) => {
                *out = true;
                return SiftStatus::Ok;
            }
            Ok(true) => {}
            Err(st) => return st,
        }
        let mut live = [0u64; SIFT_OFFMASK_WORDS];
        if let Err(st) = seg_page_live_rs(
            s,
            &dc,
            (blk as usize) & (SIFT_SB_PAGES - 1),
            live.as_mut_ptr(),
            err,
        ) {
            return st;
        }
        let off = (key & 0xFFFF) as i32 - 1;
        *out = off >= 0
            && (off as usize) < SIFT_OFFMASK_WORDS * 64
            && ((live[(off as usize) / 64] >> ((off as usize) % 64)) & 1) != 0;
    }
    SiftStatus::Ok
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_seg_term_stats(
    seg: *mut CSiftSegment,
    info: *mut SiftTermInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarded to `seg_term_stats_rs`.
    unsafe {
        seg_term_stats_rs(&mut *seg, &mut *info, err)
            .err()
            .unwrap_or(SiftStatus::Ok)
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_seg_term_live(
    seg: *mut CSiftSegment,
    info: *const SiftTermInfo,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        let s = &mut *seg;
        if (s.entry.flags & SIFT_SEG_DIRTY) == 0 {
            *out = true;
            return SiftStatus::Ok;
        }
        if s.fmt >= SIFT_SEGFMT_LIVEROWS {
            let mut t = *info;
            if let Err(st) = seg_term_stats_rs(s, &mut t, err) {
                return st;
            }
            *out = t.ldf > 0;
            return SiftStatus::Ok;
        }
        let mut cx: *mut c_void = ptr::null_mut();
        st_try!(r3_host_mcxt_create(
            r3_host_mcxt_current(),
            c"sift term live".as_ptr(),
            true,
            &raw mut cx,
            err,
        ));
        let mut pc: *mut c_void = ptr::null_mut();
        let st = r3_seg_post_open(s, info, cx, false, &raw mut pc, err);
        if st != SiftStatus::Ok {
            r3_host_mcxt_delete(cx);
            return st;
        }
        let cur = r3_seg_post_cursor(pc);
        let mut live = false;
        let res = (|| -> Result<(), SiftStatus> {
            while !live {
                let mut g_ptr: *const SiftGrp = ptr::null();
                status_ok(r3_seg_cur_next(cur, &raw mut g_ptr, err))?;
                if g_ptr.is_null() {
                    break;
                }
                let g = &*g_ptr;
                let mut dc = core::mem::zeroed::<CSiftDocChunk>();
                if !seg_docs_rs(s, g.gid, &mut dc, err)? || !dc.dirty {
                    live = true;
                    break;
                }
                let mut off = g.off;
                'grp: for wd in 0..SIFT_PAGEMASK_WORDS {
                    let mut m = g.pages[wd];
                    while m != 0 {
                        let bit = m.trailing_zeros() as usize;
                        let mut mask = [0u64; SIFT_OFFMASK_WORDS];
                        let mut plive = [0u64; SIFT_OFFMASK_WORDS];
                        ptr::copy_nonoverlapping(off, mask.as_mut_ptr().cast(), g.w as usize);
                        seg_page_live_rs(s, &dc, wd * 64 + bit, plive.as_mut_ptr(), err)?;
                        for k in 0..SIFT_OFFMASK_WORDS {
                            if (mask[k] & plive[k]) != 0 {
                                live = true;
                                break 'grp;
                            }
                        }
                        off = off.add(g.w as usize);
                        m &= m - 1;
                    }
                }
            }
            Ok(())
        })();
        r3_seg_sr_release(&raw mut s.sr);
        r3_host_mcxt_delete(cx);
        if let Err(st) = res {
            return st;
        }
        *out = live;
    }
    SiftStatus::Ok
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_seg_live_rank(
    seg: *mut CSiftSegment,
    key: u64,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        let s = &mut *seg;
        let blk = sift_key_block(key);
        let page = (blk as usize) & (SIFT_SB_PAGES - 1);
        let off = (key & 0xFFFF) as i32 - 1;
        let mut dc = core::mem::zeroed::<CSiftDocChunk>();
        let mut present = [0u64; SIFT_OFFMASK_WORDS];
        let mut live = [0u64; SIFT_OFFMASK_WORDS];
        let mut rank = 0u64;
        let mut found = false;
        let res = (|| -> Result<(), SiftStatus> {
            if off >= 0
                && (off as usize) < SIFT_OFFMASK_WORDS * 64
                && seg_docs_rs(s, sift_block_sb(blk), &mut dc, err)?
                && ((dc.pagemask[page / 64] >> (page % 64)) & 1) != 0
            {
                seg_page_rs(s, &dc, page, present.as_mut_ptr(), ptr::null_mut(), err)?;
                seg_page_live_rs(s, &dc, page, live.as_mut_ptr(), err)?;
                let uoff = off as usize;
                found = ((live[uoff / 64] >> (uoff % 64)) & 1) != 0;
                if found {
                    let dm = &*docmap_rs(s, err)?;
                    rank = dc.rank_base + u64::from((*dm.ix).before[page]);
                    for &pw in present.iter().take(uoff / 64) {
                        rank += u64::from(pc64(pw));
                    }
                    rank += u64::from(pc64(present[uoff / 64] & ((1u64 << (uoff % 64)) - 1)));
                }
            }
            Ok(())
        })();
        r3_seg_sr_release(&raw mut s.sr);
        if let Err(st) = res {
            return st;
        }
        *out = if found { rank as i64 } else { -1 };
    }
    SiftStatus::Ok
}
