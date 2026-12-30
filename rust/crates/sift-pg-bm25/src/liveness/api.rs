use super::core::{
    live2_key, live2_mask, live2_rs, seg_page_live_rs, seg_page_mask_live_rs, seg_term_stats_rs,
};
use crate::SiftTermInfo;
use crate::host::{pg_mcxt_create, pg_mcxt_current, pg_mcxt_delete};
use crate::seg_abi::{
    CSiftDocChunk, CSiftLive2HeaderData, CSiftSegment, SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES,
    SIFT_SEG_DIRTY, SIFT_SEGFMT_LIVEROWS, pc64, seg_cur_next, seg_live_of, seg_live2_header,
    seg_post_open, seg_sr_release, sift_block_sb, sift_key_block,
};
use crate::segment::{docmap_rs, seg_docs_rs, seg_page_rs, seg_sb_dirty_rs};
use core::ffi::c_int;
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::zero::FromZeros;
pub(crate) unsafe fn seg_live_mask_rs(
    s: &mut CSiftSegment,
    sb: u32,
    page: c_int,
    mask: *mut u64,
    err: *mut SiftErrBuf,
) -> Result<c_int, SiftStatus> {
    unsafe {
        if s.fmt >= SIFT_SEGFMT_LIVEROWS {
            return live2_mask(s, sb, page as usize, mask, err);
        }
        let mut dc = <CSiftDocChunk as FromZeros>::new_zeroed();
        if seg_docs_rs(s, sb, &mut dc, err)? {
            seg_page_mask_live_rs(s, &dc, page as usize, mask, err)
        } else {
            Ok(0)
        }
    }
}
pub(crate) unsafe fn seg_lookup_rs(
    s: &mut CSiftSegment,
    term: *const u8,
    len: c_int,
    info: *mut SiftTermInfo,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let mut found = false;
        crate::dict_read_api::dict_lookup_status(
            s.dict.cast(),
            term.cast(),
            len,
            info,
            &raw mut found,
            err,
        )
        .into_result()?;
        if !found {
            return Ok(false);
        }
        if (s.entry.flags & SIFT_SEG_DIRTY) != 0 {
            seg_term_stats_rs(s, &mut *info, err)?;
        }
        Ok(true)
    }
}
pub(crate) unsafe fn seg_live_stable_rs(
    s: &mut CSiftSegment,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        if (s.entry.flags & SIFT_SEG_DIRTY) == 0 {
            return Ok(true);
        }
        if s.fmt < SIFT_SEGFMT_LIVEROWS {
            return Ok(false);
        }
        let l = seg_live_of(s);
        let mut h = CSiftLive2HeaderData::default();
        crate::host::res_val_to_status(seg_live2_header(&raw const l, &raw mut h), err)?;
        let kept = (*live2_rs(s, err)?).h;
        Ok(kept.tbl_ndead == kept.ndead && h.ndead == kept.ndead)
    }
}
pub(crate) unsafe fn seg_key_live_rs(
    s: &mut CSiftSegment,
    key: u64,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        if (s.entry.flags & SIFT_SEG_DIRTY) == 0 {
            return Ok(true);
        }
        if s.fmt >= SIFT_SEGFMT_LIVEROWS {
            return live2_key(s, key, err);
        }
        let blk = sift_key_block(key);
        let sb = sift_block_sb(blk);
        if !seg_sb_dirty_rs(s, sb, err)? {
            return Ok(true);
        }
        let mut dc = <CSiftDocChunk as FromZeros>::new_zeroed();
        if !seg_docs_rs(s, sb, &mut dc, err)? {
            return Ok(true);
        }
        let mut live = [0u64; SIFT_OFFMASK_WORDS];
        seg_page_live_rs(
            s,
            &dc,
            (blk as usize) & (SIFT_SB_PAGES - 1),
            live.as_mut_ptr(),
            err,
        )?;
        let off = (key & 0xFFFF) as i32 - 1;
        Ok(off >= 0
            && (off as usize) < SIFT_OFFMASK_WORDS * 64
            && ((live[(off as usize) / 64] >> ((off as usize) % 64)) & 1) != 0)
    }
}
pub(crate) unsafe fn seg_term_live_rs(
    s: &mut CSiftSegment,
    info: *const SiftTermInfo,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        if (s.entry.flags & SIFT_SEG_DIRTY) == 0 {
            return Ok(true);
        }
        if s.fmt >= SIFT_SEGFMT_LIVEROWS {
            let mut t = *info;
            seg_term_stats_rs(s, &mut t, err)?;
            return Ok(t.ldf > 0);
        }
        let mut cx = ptr::null_mut();
        pg_mcxt_create(
            pg_mcxt_current(),
            c"sift term live".as_ptr(),
            true,
            &raw mut cx,
            err,
        )
        .into_result()?;
        let pc = seg_post_open(s, info, cx, false);
        let cur = crate::posting_api::sift_post_cursor(pc.cast()).cast();
        let res = (|| -> Result<bool, SiftStatus> {
            loop {
                let g_ptr = seg_cur_next(cur);
                if g_ptr.is_null() {
                    return Ok(false);
                }
                let g = &*g_ptr;
                let mut dc = <CSiftDocChunk as FromZeros>::new_zeroed();
                if !seg_docs_rs(s, g.gid, &mut dc, err)? || !dc.dirty {
                    return Ok(true);
                }
                let mut off = g.off;
                for wd in 0..SIFT_PAGEMASK_WORDS {
                    let mut m = g.pages[wd];
                    while m != 0 {
                        let bit = m.trailing_zeros() as usize;
                        let mut mask = [0u64; SIFT_OFFMASK_WORDS];
                        let mut plive = [0u64; SIFT_OFFMASK_WORDS];
                        sift_pg_base::guard::copy_opt(off, mask.as_mut_ptr().cast(), g.w as usize);
                        seg_page_live_rs(s, &dc, wd * 64 + bit, plive.as_mut_ptr(), err)?;
                        for k in 0..SIFT_OFFMASK_WORDS {
                            if (mask[k] & plive[k]) != 0 {
                                return Ok(true);
                            }
                        }
                        off = off.add(g.w as usize);
                        m &= m - 1;
                    }
                }
            }
        })();
        seg_sr_release(&raw mut s.sr);
        pg_mcxt_delete(cx);
        res
    }
}
pub(crate) unsafe fn seg_live_rank_rs(
    s: &mut CSiftSegment,
    key: u64,
    err: *mut SiftErrBuf,
) -> Result<i64, SiftStatus> {
    unsafe {
        let blk = sift_key_block(key);
        let page = (blk as usize) & (SIFT_SB_PAGES - 1);
        let off = (key & 0xFFFF) as i32 - 1;
        let mut dc = <CSiftDocChunk as FromZeros>::new_zeroed();
        let mut present = [0u64; SIFT_OFFMASK_WORDS];
        let mut live = [0u64; SIFT_OFFMASK_WORDS];
        let res = (|| -> Result<i64, SiftStatus> {
            if off >= 0
                && (off as usize) < SIFT_OFFMASK_WORDS * 64
                && seg_docs_rs(s, sift_block_sb(blk), &mut dc, err)?
                && ((dc.pagemask[page / 64] >> (page % 64)) & 1) != 0
            {
                seg_page_rs(s, &dc, page, present.as_mut_ptr(), ptr::null_mut(), err)?;
                seg_page_live_rs(s, &dc, page, live.as_mut_ptr(), err)?;
                let uoff = off as usize;
                if ((live[uoff / 64] >> (uoff % 64)) & 1) != 0 {
                    let dm = &*docmap_rs(s, err)?;
                    let mut rank = dc.rank_base + u64::from((*dm.ix).before[page]);
                    for &pw in present.iter().take(uoff / 64) {
                        rank += u64::from(pc64(pw));
                    }
                    rank += u64::from(pc64(present[uoff / 64] & ((1u64 << (uoff % 64)) - 1)));
                    return Ok(rank as i64);
                }
            }
            Ok(-1)
        })();
        seg_sr_release(&raw mut s.sr);
        res
    }
}
