//! Segment liveness core operations (format 1 rank-bits and format 2 live2 rows).

use crate::r3_bm25_ffi::status::status_ok;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::format::SIFT_OFFMASK_WORDS;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25_simd::SiftGrp;
use crate::flip1_bm25::SiftTermInfo;

use crate::r3_bm25_ffi::kernels::sift_kern;
use crate::r3_bm25_ffi::seg_abi::{
    CDocMap, CLive2, CSiftDocChunk, CSiftLive2Dead, CSiftLive2HeaderData, CSiftLive2RegionData,
    CSiftSegment, SIFT_MAX_OFFSET, SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES, SIFT_SEG_DIRTY,
    SIFT_SEGFMT_F21, SIFT_SEGFMT_FIELDLIVE, SIFT_SEGFMT_LIVEROWS, SIFT_SIMD_ALIGN, live_start,
    live2_dirty_start, pc64, r3_seg_grp_and_count, r3_seg_live_clear, r3_seg_live_copy,
    r3_seg_live2_clear, r3_seg_live2_dead, r3_seg_live2_header, r3_seg_live2_region,
    r3_seg_mark_dirty, seg_live_of, sift_block_sb, sift_key_block,
};
use crate::r3_bm25_ffi::segment::{
    docmap_rs, indexed_rs, loaded_rs, note_sb_dirty, seg_corrupt, seg_docs_rs, seg_page_rs,
    seg_sb_dirty_rs,
};

const PAGE_RANK_WORDS: usize = SIFT_MAX_OFFSET.div_ceil(64);
pub(super) const SIFT_DEAD_RECOUNT_PCT: u64 = 5;

pub(crate) unsafe fn live2_rs(
    seg: &mut CSiftSegment,
    err: *mut SiftErrBuf,
) -> Result<*mut CLive2, SiftStatus> {
    if !seg.l2.is_null() {
        return Ok(seg.l2);
    }
    // SAFETY: `seg` and `seg.hdr` are valid.
    unsafe {
        let l = seg_live_of(seg);
        let raw =
            crate::r3_bm25_ffi::host::host_alloc_typed::<CLive2>(seg.mcxt, 1, true, false, err)?;
        let l2 = &mut *raw;
        status_ok(r3_seg_live2_header(&raw const l, &raw mut l2.h, err))?;
        let mut nfields = 0;
        status_ok(crate::r3_bm25_ffi::segment::sift_rs_r3_seg_nfields(
            seg,
            &raw mut nfields,
            err,
        ))?;
        let has_fl = (seg.fmt >= SIFT_SEGFMT_FIELDLIVE && seg.fmt < SIFT_SEGFMT_F21)
            || (seg.fmt >= SIFT_SEGFMT_F21 && nfields > 0);
        let dirty_off = live2_dirty_start(&l2.h);
        if has_fl != (dirty_off != size_of::<CSiftLive2HeaderData>() as u64) {
            return Err(seg_corrupt(
                seg,
                c"The liveness field sums do not match segment format.",
                err,
            ));
        }
        seg.l2 = raw.cast();
        Ok(seg.l2)
    }
}

pub(super) unsafe fn grp_row(g: &SiftGrp, page: usize) -> *const u8 {
    let wd = page / 64;
    let bit = page % 64;
    if ((g.pages[wd] >> bit) & 1) == 0 {
        return ptr::null();
    }
    let mut idx = 0u32;
    for j in 0..wd {
        idx += pc64(g.pages[j]);
    }
    idx += pc64(g.pages[wd] & ((1u64 << bit) - 1));
    // SAFETY: `g.off` holds `np * g.w` bytes.
    unsafe { g.off.add((idx as usize) * (g.w as usize)) }
}

pub(crate) unsafe fn live2_rows_rs(
    seg: &mut CSiftSegment,
    sb: u32,
    err: *mut SiftErrBuf,
) -> Result<*const SiftGrp, SiftStatus> {
    // SAFETY: `seg` and `seg.hdr` are valid.
    unsafe {
        let l2 = &mut *live2_rs(seg, err)?;
        if !l2.rok || l2.rsb != sb {
            let l = seg_live_of(seg);
            let (sb_lo, sb_hi) = ((*seg.hdr).sb_lo, (*seg.hdr).sb_hi);
            l2.rok = false;
            if sb < sb_lo || sb > sb_hi {
                return Ok(ptr::null());
            }
            let mut len = 0u64;
            let mut rstart = 0u64;
            status_ok(r3_seg_live2_region(
                &raw const l,
                &raw const l2.h,
                sb - sb_lo,
                &raw mut len,
                &raw mut rstart,
                err,
            ))?;
            l2.rstart = rstart;
            if len == 0 {
                return Ok(ptr::null());
            }
            let r_sz = size_of::<CSiftLive2RegionData>() as u64;
            let max_len = r_sz + (SIFT_SB_PAGES * SIFT_OFFMASK_WORDS * size_of::<u64>()) as u64;
            if len < r_sz || len > max_len {
                return Err(seg_corrupt(
                    seg,
                    c"Live rows region has invalid length.",
                    err,
                ));
            }
            let need = (len as usize) + 24;
            crate::r3_bm25_ffi::host::host_ensure_aligned_buf(
                seg.mcxt,
                &mut l2.rbuf,
                &mut l2.rcap,
                need,
                4096,
                SIFT_SIMD_ALIGN,
                err,
            )?;
            status_ok(r3_seg_live_copy(
                &raw const l,
                rstart,
                len as usize,
                l2.rbuf.add(24),
                err,
            ))?;
            let r = &*l2.rbuf.add(24).cast::<CSiftLive2RegionData>();
            let mut pc_pages = 0u32;
            for w in &r.pages {
                pc_pages += pc64(*w);
            }
            if r.w == 0
                || (r.w % 8) != 0
                || (r.w as usize) > SIFT_OFFMASK_WORDS * 8
                || r.np == 0
                || (r.np as usize) > SIFT_SB_PAGES
                || len != r_sz + u64::from(r.np) * u64::from(r.w)
                || r.np != pc_pages
            {
                return Err(seg_corrupt(
                    seg,
                    c"Live rows region header is inconsistent.",
                    err,
                ));
            }
            l2.grp = SiftGrp {
                gid: sb,
                w: r.w,
                pages: [0; 4],
                off: l2.rbuf.add(24 + size_of::<CSiftLive2RegionData>()),
                base: 0,
                n: 0,
            };
            l2.grp.pages[..SIFT_PAGEMASK_WORDS].copy_from_slice(&r.pages);
            l2.rsb = sb;
            l2.rok = true;
        }
        Ok(&raw const l2.grp)
    }
}

pub(super) unsafe fn live2_mask(
    seg: &mut CSiftSegment,
    sb: u32,
    page: usize,
    mask: *mut u64,
    err: *mut SiftErrBuf,
) -> Result<c_int, SiftStatus> {
    // SAFETY: `mask` holds `SIFT_OFFMASK_WORDS` u64s.
    unsafe {
        let g_ptr = live2_rows_rs(seg, sb, err)?;
        let (row, nw) = if g_ptr.is_null() {
            (ptr::null::<u64>(), 0usize)
        } else {
            let g = &*g_ptr;
            (grp_row(g, page).cast::<u64>(), (g.w / 8) as usize)
        };
        let mut n = 0u32;
        for k in 0..SIFT_OFFMASK_WORDS {
            let rw = if !row.is_null() && k < nw {
                *row.add(k)
            } else {
                0
            };
            *mask.add(k) &= rw;
            n += pc64(*mask.add(k));
        }
        Ok(n as c_int)
    }
}

unsafe fn sum_grp_page_masks(
    g: &SiftGrp,
    pages: *const u64,
    mut count_page: impl FnMut(usize, *mut u64) -> Result<c_int, SiftStatus>,
) -> Result<u64, SiftStatus> {
    let mut off = g.off;
    let mut n = 0u64;
    // SAFETY: `pages` holds `SIFT_PAGEMASK_WORDS` u64s and `g.off` covers set pages.
    unsafe {
        for wd in 0..SIFT_PAGEMASK_WORDS {
            let mut m = g.pages[wd];
            while m != 0 {
                let bit = m.trailing_zeros() as usize;
                if ((*pages.add(wd) >> bit) & 1) != 0 {
                    let mut mask = [0u64; SIFT_OFFMASK_WORDS];
                    ptr::copy_nonoverlapping(off, mask.as_mut_ptr().cast(), g.w as usize);
                    n += count_page(wd * 64 + bit, mask.as_mut_ptr())? as u64;
                }
                off = off.add(g.w as usize);
                m &= m - 1;
            }
        }
    }
    Ok(n)
}

unsafe fn live2_count(
    seg: &mut CSiftSegment,
    g: &SiftGrp,
    pages: *const u64,
    err: *mut SiftErrBuf,
) -> Result<u64, SiftStatus> {
    // SAFETY: `pages` holds `SIFT_PAGEMASK_WORDS` u64s.
    unsafe {
        let rows_ptr = live2_rows_rs(seg, g.gid, err)?;
        if rows_ptr.is_null() {
            return Ok(0);
        }
        let mut same = true;
        for wd in 0..SIFT_PAGEMASK_WORDS {
            if *pages.add(wd) != g.pages[wd] {
                same = false;
                break;
            }
        }
        if same {
            return Ok(u64::from(r3_seg_grp_and_count(g, rows_ptr)));
        }
        sum_grp_page_masks(g, pages, |page, mask| {
            live2_mask(seg, g.gid, page, mask, err)
        })
    }
}

unsafe fn live_sb_bits(
    seg: &mut CSiftSegment,
    dm: &mut CDocMap,
    dc: &CSiftDocChunk,
    err: *mut SiftErrBuf,
) -> Result<*const u8, SiftStatus> {
    // SAFETY: `seg` and `dm` are valid.
    unsafe {
        if !dm.live_ok || dm.live_sb != dc.sb {
            let l = seg_live_of(seg);
            let first = live_start(l.nsb) + dc.rank_base / 8;
            let len = ((dc.rank_base % 8) + u64::from(dc.ndocs)).div_ceil(8) as usize;
            let pad = (PAGE_RANK_WORDS + 1) * size_of::<u64>();
            dm.live_ok = false;
            dm.live_om_ok = false;
            crate::r3_bm25_ffi::host::host_ensure_aligned_buf(
                seg.mcxt,
                &mut dm.live_bits,
                &mut dm.live_cap,
                len + pad,
                1024,
                SIFT_SIMD_ALIGN,
                err,
            )?;
            status_ok(r3_seg_live_copy(
                &raw const l,
                first,
                len,
                dm.live_bits,
                err,
            ))?;
            ptr::write_bytes(dm.live_bits.add(len), 0, pad);
            dm.live_sb = dc.sb;
            dm.live_ok = true;
        }
        Ok(dm.live_bits)
    }
}

pub(crate) unsafe fn seg_page_mask_live_rs(
    seg: &mut CSiftSegment,
    dc: &CSiftDocChunk,
    page: usize,
    mask: *mut u64,
    err: *mut SiftErrBuf,
) -> Result<c_int, SiftStatus> {
    if seg.fmt >= SIFT_SEGFMT_LIVEROWS {
        // SAFETY: forwarded to `live2_mask`.
        return unsafe { live2_mask(seg, dc.sb, page, mask, err) };
    }
    // SAFETY: `seg`, `dc`, `mask` are valid.
    unsafe {
        let dm = &mut *indexed_rs(seg, dc, err)?;
        let bits = live_sb_bits(seg, dm, dc, err)?.cast::<u64>();
        let ix = &*dm.ix;
        let nw = if !ix.rows[page].is_null() {
            (ix.rowlen[page] as usize).div_ceil(64)
        } else {
            0
        };
        let expand = (*sift_kern.load(Ordering::Acquire)).expand;
        let left = expand(
            mask,
            mask,
            dm.om
                .add(usize::from(ix.maskidx[page]) * SIFT_OFFMASK_WORDS),
            bits,
            ((dc.rank_base % 8) as u32) + ix.before[page],
            nw as c_int,
        );
        if nw < SIFT_OFFMASK_WORDS {
            ptr::write_bytes(mask.add(nw), 0, SIFT_OFFMASK_WORDS - nw);
        }
        Ok(left)
    }
}

unsafe fn live_sb_offsets(
    seg: &mut CSiftSegment,
    dm: &mut CDocMap,
    dc: &CSiftDocChunk,
    err: *mut SiftErrBuf,
) -> Result<*const u64, SiftStatus> {
    // SAFETY: `seg` and `dm` are valid.
    unsafe {
        let bits = live_sb_bits(seg, dm, dc, err)?.cast::<u64>();
        if dm.live_om_ok {
            return Ok(dm.live_om);
        }
        if dm.live_om.is_null() {
            dm.live_om = crate::r3_bm25_ffi::host::host_alloc_aligned_typed::<u64>(
                seg.mcxt,
                SIFT_SB_PAGES * SIFT_OFFMASK_WORDS,
                SIFT_SIMD_ALIGN,
                false,
                err,
            )?;
        }
        let nw = dm.nwmax as usize;
        let np = dm.np as usize;
        let rows = dm.live_om;
        for k in 0..np {
            for j in 0..nw {
                *rows.add(k * nw + j) = *dm.om.add(k * SIFT_OFFMASK_WORDS + j);
            }
        }
        let expand = (*sift_kern.load(Ordering::Acquire)).expand;
        expand(
            rows,
            rows,
            rows,
            bits,
            (dc.rank_base % 8) as u32,
            (np * nw) as c_int,
        );
        dm.live_om_ok = true;
        Ok(rows)
    }
}

pub(crate) unsafe fn seg_live_rows_rs(
    seg: &mut CSiftSegment,
    sb: u32,
    legacy: *mut SiftGrp,
    err: *mut SiftErrBuf,
) -> Result<*const SiftGrp, SiftStatus> {
    if seg.fmt >= SIFT_SEGFMT_LIVEROWS {
        // SAFETY: forwarded to `live2_rows_rs`.
        return unsafe { live2_rows_rs(seg, sb, err) };
    }
    // SAFETY: `seg` and `legacy` are valid.
    unsafe {
        let mut dc = core::mem::zeroed::<CSiftDocChunk>();
        if !seg_docs_rs(seg, sb, &mut dc, err)? {
            return Ok(ptr::null());
        }
        let dm = &mut *loaded_rs(seg, &dc, err)?;
        let off = live_sb_offsets(seg, dm, &dc, err)?;
        *legacy = SiftGrp {
            gid: sb,
            w: (dm.nwmax * 8) as u32,
            pages: [0; 4],
            off: off.cast(),
            base: 0,
            n: 0,
        };
        (&mut (*legacy).pages)[..SIFT_PAGEMASK_WORDS].copy_from_slice(&dm.pagemask);
        Ok(legacy)
    }
}

pub(crate) unsafe fn seg_live_count_rs(
    seg: &mut CSiftSegment,
    g: &SiftGrp,
    pages: *const u64,
    err: *mut SiftErrBuf,
) -> Result<u64, SiftStatus> {
    if seg.fmt >= SIFT_SEGFMT_LIVEROWS {
        // SAFETY: forwarded to `live2_count`.
        return unsafe { live2_count(seg, g, pages, err) };
    }
    // SAFETY: `seg`, `g`, `pages` are valid.
    unsafe {
        let mut dc = core::mem::zeroed::<CSiftDocChunk>();
        if !seg_docs_rs(seg, g.gid, &mut dc, err)? {
            return Ok(0);
        }
        let dm = &mut *loaded_rs(seg, &dc, err)?;
        let mut sel = 0u32;
        let mut same = true;
        for wd in 0..SIFT_PAGEMASK_WORDS {
            let pw = *pages.add(wd);
            sel += pc64(pw);
            if pw != g.pages[wd] {
                same = false;
            }
        }
        if same && (dm.live_om_ok || (sel as i64) * 12 >= i64::from(dm.np) * i64::from(dm.nwmax)) {
            let mut rows = SiftGrp {
                gid: dc.sb,
                w: (dm.nwmax * 8) as u32,
                pages: [0; 4],
                off: live_sb_offsets(seg, dm, &dc, err)?.cast(),
                base: 0,
                n: 0,
            };
            rows.pages[..SIFT_PAGEMASK_WORDS].copy_from_slice(&dm.pagemask);
            return Ok(u64::from(r3_seg_grp_and_count(g, &raw const rows)));
        }
        sum_grp_page_masks(g, pages, |page, mask| {
            seg_page_mask_live_rs(seg, &dc, page, mask, err)
        })
    }
}

pub(crate) unsafe fn seg_page_live_rs(
    seg: &mut CSiftSegment,
    dc: &CSiftDocChunk,
    page: usize,
    live: *mut u64,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: forwarded to `seg_page_rs` and `seg_page_mask_live_rs`.
    unsafe {
        if seg_page_rs(seg, dc, page, live, ptr::null_mut(), err)? && dc.dirty {
            seg_page_mask_live_rs(seg, dc, page, live, err)?;
        }
    }
    Ok(())
}

pub(crate) unsafe fn seg_live_totals_rs(
    seg: &mut CSiftSegment,
    ndocs: *mut u64,
    sum_dl: *mut u64,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `seg` and `seg.hdr` are valid.
    unsafe {
        let mut n = (*seg.hdr).ndocs;
        let mut s = (*seg.hdr).sum_dl;
        if seg.fmt >= SIFT_SEGFMT_LIVEROWS && (seg.entry.flags & SIFT_SEG_DIRTY) != 0 {
            let h = (*live2_rs(seg, err)?).h;
            n -= u64::from(h.ndead);
            s -= h.dead_dl;
        }
        *ndocs = n;
        *sum_dl = s;
    }
    Ok(())
}

pub(super) unsafe fn live2_key(
    seg: &mut CSiftSegment,
    key: u64,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let blk = sift_key_block(key);
    let off = (key & 0xFFFF) as i32 - 1;
    let sb = sift_block_sb(blk);
    // SAFETY: `seg` is valid.
    unsafe {
        if !seg_sb_dirty_rs(seg, sb, err)? {
            return Ok(true);
        }
        let g = live2_rows_rs(seg, sb, err)?;
        if g.is_null() {
            return Ok(false);
        }
        let row = grp_row(&*g, (blk as usize) & (SIFT_SB_PAGES - 1)).cast::<u64>();
        if row.is_null()
            || off < 0
            || (off as usize) >= SIFT_OFFMASK_WORDS * 64
            || (off as usize) / 64 >= ((*g).w / 8) as usize
        {
            return Ok(false);
        }
        let uoff = off as usize;
        Ok(((*row.add(uoff / 64) >> (uoff % 64)) & 1) != 0)
    }
}

pub(crate) unsafe fn seg_term_stats_rs(
    seg: &mut CSiftSegment,
    info: &mut SiftTermInfo,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    info.ldf = info.df;
    if seg.fmt < SIFT_SEGFMT_LIVEROWS || (seg.entry.flags & SIFT_SEG_DIRTY) == 0 {
        return Ok(());
    }
    // SAFETY: `seg` and `seg.hdr` are valid.
    unsafe {
        if info.slot >= 0 {
            let l = seg_live_of(seg);
            let kh = (*live2_rs(seg, err)?).h;
            let mut dead = 0u32;
            status_ok(r3_seg_live2_dead(
                &raw const l,
                &raw const kh,
                info.slot as u32,
                &raw mut dead,
                err,
            ))?;
            info.ldf -= info.df.min(dead);
            if kh.tbl_ndead < kh.ndead && info.ldf > 0 {
                let ndocs = (*seg.hdr).ndocs;
                let f =
                    (ndocs - u64::from(kh.ndead)) as f64 / (ndocs - u64::from(kh.tbl_ndead)) as f64;
                info.ldf = if f == 0.0 {
                    0
                } else {
                    1u32.max((f64::from(info.ldf) * f + 0.5) as u32)
                };
            }
        } else {
            for i in 0..(info.df as usize) {
                if !live2_key(seg, info.inline_keys[i], err)? {
                    info.ldf -= 1;
                }
            }
        }
    }
    Ok(())
}

pub(super) unsafe fn delete_ranks(
    seg: &mut CSiftSegment,
    sb: u32,
    dead: *const u64,
    nd: c_int,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `seg` and `dead[0..nd]` are valid.
    unsafe {
        let l = seg_live_of(seg);
        status_ok(r3_seg_mark_dirty(seg.index, &raw mut seg.entry, err))?;
        status_ok(r3_seg_live_clear(
            &raw const l,
            sb - (*seg.hdr).sb_lo,
            dead,
            nd,
            err,
        ))?;
        let dm = &mut *docmap_rs(seg, err)?;
        dm.live_ok = false;
        dm.live_om_ok = false;
        note_sb_dirty(seg, sb);
    }
    Ok(())
}

pub(super) unsafe fn delete_bits2(
    seg: &mut CSiftSegment,
    sb: u32,
    bits: *const u64,
    nd: c_int,
    dead: &mut CSiftLive2Dead,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `seg` and `bits[0..nd]` are valid.
    unsafe {
        let l = seg_live_of(seg);
        status_ok(r3_seg_mark_dirty(seg.index, &raw mut seg.entry, err))?;
        let l2 = &mut *live2_rs(seg, err)?;
        status_ok(r3_seg_live2_clear(
            &raw const l,
            &raw const l2.h,
            sb - (*seg.hdr).sb_lo,
            bits,
            nd,
            dead,
            err,
        ))?;
        l2.rok = false;
        l2.h.ndead += nd as u32;
        l2.h.dead_dl += dead.dl;
        note_sb_dirty(seg, sb);
    }
    Ok(())
}
