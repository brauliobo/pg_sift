use crate::SiftTermInfo;
use crate::host::{alloc_aligned, alloc_typed, host_ensure_aligned_buf};
use crate::kernels::sift_kern;
#[cfg(feature = "host-pg")]
use crate::seg_abi::CSiftLive2Dead;
use crate::seg_abi::{
    CDocMap, CLive2, CSiftDocChunk, CSiftLive2HeaderData, CSiftLive2RegionData, CSiftSegment, SIFT_MAX_OFFSET,
    SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES, SIFT_SEG_DIRTY, SIFT_SEGFMT_F21, SIFT_SEGFMT_FIELDLIVE, SIFT_SEGFMT_LIVEROWS,
    SIFT_SIMD_ALIGN, live_start, live2_dirty_start, pc64, seg_live_copy, seg_live_of, seg_live2_dead, seg_live2_header,
    seg_live2_region, sift_block_sb, sift_key_block,
};
use crate::seg_abi::{GroupPages, OffsetMask, PageMask};
#[cfg(feature = "host-pg")]
use crate::segment::{docmap_rs, note_sb_dirty};
use crate::segment::{indexed_rs, loaded_rs, seg_corrupt_err, seg_docs_rs, seg_page_rs, seg_sb_dirty_rs};
use core::ffi::c_int;
use core::mem::size_of;
#[cfg(feature = "host-pg")]
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::bm25::simd::SiftGrp;
const PAGE_RANK_WORDS: usize = SIFT_MAX_OFFSET.div_ceil(64);
#[cfg(feature = "host-pg")]
pub(super) const SIFT_DEAD_RECOUNT_PCT: u64 = 5;
pub(crate) unsafe fn live2_rs(seg: &mut CSiftSegment) -> Result<&mut CLive2, SiftError> {
    if !seg.l2.is_null() {
        return Ok(unsafe { &mut *seg.l2 });
    }
    unsafe {
        let l = seg_live_of(seg);
        let raw = alloc_typed::<CLive2>(seg.context(), 1, true, false)?.as_mut_ptr().cast::<CLive2>();
        let l2 = &mut *raw;
        l2.h = seg_live2_header(&l)?;
        let nfields = crate::segment::seg_nfields_rs(seg)?;
        let has_fl = (seg.fmt >= SIFT_SEGFMT_FIELDLIVE && seg.fmt < SIFT_SEGFMT_F21)
            || (seg.fmt >= SIFT_SEGFMT_F21 && nfields > 0);
        let dirty_off = live2_dirty_start(&l2.h);
        if has_fl != (dirty_off != size_of::<CSiftLive2HeaderData>() as u64) {
            return Err(seg_corrupt_err(seg, sift_bm25::damage::FIELD_SUMS));
        }
        seg.l2 = raw;
        Ok(l2)
    }
}
unsafe fn grp_row(g: &SiftGrp, page: usize) -> &[[u8; 8]] {
    let (wd, bit) = (page / 64, page % 64);
    if ((g.pages[wd] >> bit) & 1) == 0 {
        return &[];
    }
    let idx = sift_bm25::segment::masks::pages_before(&g.pages, page);
    let width = g.w as usize;
    unsafe { opt_slice(g.off.add(idx * width), width) }.as_chunks::<8>().0
}
pub(crate) unsafe fn live_rows_for(seg: &mut CSiftSegment, sb: u32, pages: &PageMask) -> Result<SiftGrp, SiftError> {
    unsafe {
        live2_rows_rs(seg, sb)?
            .filter(|g| g.pages[..pages.len()] == *pages && g.pages[pages.len()..].iter().all(|&w| w == 0))
            .ok_or_else(|| seg_corrupt_err(seg, c"The live rows of SB are not those of its pages."))
    }
}
pub(crate) unsafe fn live2_rows_rs(seg: &mut CSiftSegment, sb: u32) -> Result<Option<SiftGrp>, SiftError> {
    unsafe {
        let owner = core::ptr::from_mut(live2_rs(seg)?);
        let l2 = &mut *owner;
        if !l2.rok || l2.rsb != sb {
            let l = seg_live_of(seg);
            let (sb_lo, sb_hi) = (seg.header().sb_lo, seg.header().sb_hi);
            l2.rok = false;
            if sb < sb_lo || sb > sb_hi {
                return Ok(None);
            }
            let (rstart, len) = seg_live2_region(&l, &l2.h, sb - sb_lo)?;
            l2.rstart = rstart;
            if len == 0 {
                return Ok(None);
            }
            let r_sz = size_of::<CSiftLive2RegionData>() as u64;
            let max_len = r_sz + (SIFT_SB_PAGES * SIFT_OFFMASK_WORDS * size_of::<u64>()) as u64;
            if len < r_sz || len > max_len {
                return Err(seg_corrupt_err(seg, sift_bm25::damage::LIVE_ROWS_LENGTH));
            }
            let need = (len as usize) + 24;
            let old = opt_slice_mut(l2.rbuf.cast(), l2.rcap);
            let grown = host_ensure_aligned_buf(seg.context(), old, need, 4096, SIFT_SIMD_ALIGN)?;
            l2.rbuf = grown.as_mut_ptr().cast();
            l2.rcap = grown.len();
            seg_live_copy(&l, l2.rstart, opt_slice_mut(l2.rbuf.add(24), len as usize))?;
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
                return Err(seg_corrupt_err(seg, sift_bm25::damage::LIVE_ROWS_HEADER));
            }
            l2.grp = SiftGrp {
                gid: sb,
                w: r.w,
                pages: GroupPages::default(),
                off: l2.rbuf.add(24 + size_of::<CSiftLive2RegionData>()),
                base: 0,
                n: 0,
            };
            l2.grp.pages[..SIFT_PAGEMASK_WORDS].copy_from_slice(&r.pages);
            l2.rsb = sb;
            l2.rok = true;
        }
        Ok(Some(l2.grp))
    }
}
pub(super) unsafe fn live2_mask(
    seg: &mut CSiftSegment,
    sb: u32,
    page: usize,
    mask: &mut OffsetMask,
) -> Result<c_int, SiftError> {
    unsafe {
        let group = live2_rows_rs(seg, sb)?;
        let words = group.as_ref().map_or(&[][..], |g| grp_row(g, page));
        let mut n = 0u32;
        for (k, word) in mask.iter_mut().enumerate() {
            *word &= words.get(k).copied().map_or(0, u64::from_ne_bytes);
            n += pc64(*word);
        }
        Ok(n as i32)
    }
}
unsafe fn sum_grp_page_masks(
    g: &SiftGrp,
    pages: &GroupPages,
    mut count_page: impl FnMut(usize, &mut OffsetMask) -> Result<c_int, SiftError>,
) -> Result<u64, SiftError> {
    let (mut off, mut n) = (g.off, 0u64);
    unsafe {
        for (wd, &selected) in pages[..SIFT_PAGEMASK_WORDS].iter().enumerate() {
            let mut m = g.pages[wd];
            while m != 0 {
                let bit = m.trailing_zeros() as usize;
                if ((selected >> bit) & 1) != 0 {
                    let mut mask = OffsetMask::default();
                    sift_pg_base::guard::copy_opt(off, mask.as_mut_ptr().cast(), g.w as usize);
                    n += count_page(wd * 64 + bit, &mut mask)? as u64;
                }
                off = off.add(g.w as usize);
                m &= m - 1;
            }
        }
    }
    Ok(n)
}
unsafe fn live2_count(seg: &mut CSiftSegment, g: &SiftGrp, pages: &GroupPages) -> Result<u64, SiftError> {
    unsafe {
        let Some(rows) = live2_rows_rs(seg, g.gid)? else {
            return Ok(0);
        };
        if pages[..SIFT_PAGEMASK_WORDS] == g.pages[..SIFT_PAGEMASK_WORDS] {
            return Ok(u64::from(crate::chunk::sift_grp_and_count(g, &rows) as u32));
        }
        sum_grp_page_masks(g, pages, |page, mask| live2_mask(seg, g.gid, page, mask))
    }
}
unsafe fn live_sb_bits<'a>(
    seg: &mut CSiftSegment,
    dm: &'a mut CDocMap,
    dc: &CSiftDocChunk,
) -> Result<&'a [u8], SiftError> {
    unsafe {
        if !dm.live_ok || dm.live_sb != dc.sb {
            let l = seg_live_of(seg);
            let first = live_start(l.nsb) + dc.rank_base / 8;
            let len = ((dc.rank_base % 8) + u64::from(dc.ndocs)).div_ceil(8) as usize;
            let pad = (PAGE_RANK_WORDS + 1) * size_of::<u64>();
            dm.live_ok = false;
            dm.live_om_ok = false;
            let old = opt_slice_mut(dm.live_bits.cast(), dm.live_cap);
            let grown = host_ensure_aligned_buf(seg.context(), old, len + pad, 1024, SIFT_SIMD_ALIGN)?;
            dm.live_bits = grown.as_mut_ptr().cast();
            dm.live_cap = grown.len();
            seg_live_copy(&l, first, opt_slice_mut(dm.live_bits, len))?;
            sift_pg_base::guard::opt_slice_mut(dm.live_bits.add(len), pad).fill(0);
            dm.live_sb = dc.sb;
            dm.live_ok = true;
        }
        Ok(opt_slice(
            dm.live_bits,
            ((dc.rank_base % 8 + u64::from(dc.ndocs)).div_ceil(8) as usize) + (PAGE_RANK_WORDS + 1) * size_of::<u64>(),
        ))
    }
}
pub(crate) unsafe fn seg_page_mask_live_rs(
    seg: &mut CSiftSegment,
    dc: &CSiftDocChunk,
    page: usize,
    mask: &mut OffsetMask,
) -> Result<c_int, SiftError> {
    unsafe {
        if seg.fmt >= SIFT_SEGFMT_LIVEROWS {
            return live2_mask(seg, dc.sb, page, mask);
        }
        let dm = core::ptr::from_mut(indexed_rs(seg, dc)?);
        let bits = live_sb_bits(seg, &mut *dm, dc)?.as_ptr().cast::<u64>();
        let ix = &*(*dm).ix;
        let nw = if !ix.rows[page].is_null() { (ix.rowlen[page] as usize).div_ceil(64) } else { 0 };
        let expand = (*sift_kern.load(Ordering::Acquire)).expand;
        let left = expand(
            mask.as_mut_ptr(),
            mask.as_ptr(),
            (*dm).om.add(usize::from(ix.maskidx[page]) * SIFT_OFFMASK_WORDS),
            bits,
            ((dc.rank_base % 8) as u32) + ix.before[page],
            nw as i32,
        );
        if nw < SIFT_OFFMASK_WORDS {
            mask[nw..].fill(0);
        }
        Ok(left)
    }
}
unsafe fn live_sb_offsets<'a>(
    seg: &mut CSiftSegment,
    dm: &'a mut CDocMap,
    dc: &CSiftDocChunk,
) -> Result<&'a [u64], SiftError> {
    unsafe {
        let bits = live_sb_bits(seg, dm, dc)?.as_ptr().cast::<u64>();
        if dm.live_om_ok {
            return Ok(opt_slice(dm.live_om, dm.nwmax as usize * dm.np as usize));
        }
        if dm.live_om.is_null() {
            dm.live_om =
                alloc_aligned::<u64>(seg.context(), SIFT_SB_PAGES * SIFT_OFFMASK_WORDS, SIFT_SIMD_ALIGN, false)?
                    .as_mut_ptr()
                    .cast::<u64>();
        }
        let (nw, np, rows) = (dm.nwmax as usize, dm.np as usize, dm.live_om);
        for k in 0..np {
            sift_pg_base::guard::copy_opt(dm.om.add(k * SIFT_OFFMASK_WORDS), rows.add(k * nw), nw);
        }
        let expand = (*sift_kern.load(Ordering::Acquire)).expand;
        expand(rows, rows, rows, bits, (dc.rank_base % 8) as u32, (np * nw) as i32);
        dm.live_om_ok = true;
        Ok(opt_slice(rows, np * nw))
    }
}
pub(crate) unsafe fn seg_live_rows_rs(seg: &mut CSiftSegment, sb: u32) -> Result<Option<SiftGrp>, SiftError> {
    unsafe {
        if seg.fmt >= SIFT_SEGFMT_LIVEROWS {
            return live2_rows_rs(seg, sb);
        }
        let mut dc = <CSiftDocChunk as FromZeros>::new_zeroed();
        if !seg_docs_rs(seg, sb, &mut dc)? {
            return Ok(None);
        }
        let dm = core::ptr::from_mut(loaded_rs(seg, &dc)?);
        let off = live_sb_offsets(seg, &mut *dm, &dc)?;
        let mut legacy = SiftGrp {
            gid: sb,
            w: ((*dm).nwmax * 8) as u32,
            pages: GroupPages::default(),
            off: off.as_ptr().cast(),
            base: 0,
            n: 0,
        };
        legacy.pages[..SIFT_PAGEMASK_WORDS].copy_from_slice(&(*dm).pagemask);
        Ok(Some(legacy))
    }
}
pub(crate) unsafe fn seg_live_count_rs(
    seg: &mut CSiftSegment,
    g: &SiftGrp,
    pages: &GroupPages,
) -> Result<u64, SiftError> {
    unsafe {
        if seg.fmt >= SIFT_SEGFMT_LIVEROWS {
            return live2_count(seg, g, pages);
        }
        let mut dc = <CSiftDocChunk as FromZeros>::new_zeroed();
        if !seg_docs_rs(seg, g.gid, &mut dc)? {
            return Ok(0);
        }
        let dm = core::ptr::from_mut(loaded_rs(seg, &dc)?);
        let (mut sel, mut same) = (0u32, true);
        for (wd, &pw) in pages[..SIFT_PAGEMASK_WORDS].iter().enumerate() {
            sel += pc64(pw);
            if pw != g.pages[wd] {
                same = false;
            }
        }
        if same && ((*dm).live_om_ok || (sel as i64) * 12 >= i64::from((*dm).np) * i64::from((*dm).nwmax)) {
            let mut rows = SiftGrp {
                gid: dc.sb,
                w: ((*dm).nwmax * 8) as u32,
                pages: GroupPages::default(),
                off: live_sb_offsets(seg, &mut *dm, &dc)?.as_ptr().cast(),
                base: 0,
                n: 0,
            };
            rows.pages[..SIFT_PAGEMASK_WORDS].copy_from_slice(&(*dm).pagemask);
            return Ok(u64::from(crate::chunk::sift_grp_and_count(g, &rows) as u32));
        }
        sum_grp_page_masks(g, pages, |page, mask| seg_page_mask_live_rs(seg, &dc, page, mask))
    }
}
pub(crate) unsafe fn seg_page_live_rs(
    seg: &mut CSiftSegment,
    dc: &CSiftDocChunk,
    page: usize,
    live: &mut OffsetMask,
) -> Result<(), SiftError> {
    unsafe {
        if seg_page_rs(seg, dc, page, Some(live))?.is_some() && dc.dirty {
            seg_page_mask_live_rs(seg, dc, page, live)?;
        }
    }
    Ok(())
}
pub(crate) unsafe fn seg_live_totals_rs(seg: &mut CSiftSegment) -> Result<(u64, u64), SiftError> {
    unsafe {
        let (mut n, mut s) = (seg.header().ndocs, seg.header().sum_dl);
        if seg.fmt >= SIFT_SEGFMT_LIVEROWS && (seg.entry.flags & SIFT_SEG_DIRTY) != 0 {
            let h = (*live2_rs(seg)?).h;
            n -= u64::from(h.ndead);
            s -= h.dead_dl;
        }
        Ok((n, s))
    }
}
pub(super) unsafe fn live2_key(seg: &mut CSiftSegment, key: u64) -> Result<bool, SiftError> {
    let blk = sift_key_block(key);
    let off = (key & 0xFFFF) as i32 - 1;
    let sb = sift_block_sb(blk);
    unsafe {
        if !seg_sb_dirty_rs(seg, sb)? {
            return Ok(true);
        }
        let Some(g) = live2_rows_rs(seg, sb)? else {
            return Ok(false);
        };
        let row = grp_row(&g, (blk as usize) & (SIFT_SB_PAGES - 1));
        let off = off as usize;
        Ok(row.get(off / 64).is_some_and(|word| u64::from_ne_bytes(*word) >> (off % 64) & 1 != 0))
    }
}
pub(crate) unsafe fn seg_term_stats_rs(seg: &mut CSiftSegment, info: &mut SiftTermInfo) -> Result<(), SiftError> {
    info.ldf = info.df;
    if seg.fmt < SIFT_SEGFMT_LIVEROWS || (seg.entry.flags & SIFT_SEG_DIRTY) == 0 {
        return Ok(());
    }
    unsafe {
        if info.slot >= 0 {
            let l = seg_live_of(seg);
            let kh = (*live2_rs(seg)?).h;
            let dead = seg_live2_dead(&l, &kh, info.slot as u32)?;
            info.ldf -= info.df.min(dead);
            if kh.tbl_ndead < kh.ndead && info.ldf > 0 {
                let ndocs = seg.header().ndocs;
                let f = (ndocs - u64::from(kh.ndead)) as f64 / (ndocs - u64::from(kh.tbl_ndead)) as f64;
                info.ldf = if f == 0.0 { 0 } else { 1u32.max((f64::from(info.ldf) * f + 0.5) as u32) };
            }
        } else {
            for i in 0..(info.df as usize) {
                if !live2_key(seg, info.inline_keys[i])? {
                    info.ldf -= 1;
                }
            }
        }
    }
    Ok(())
}
#[cfg(feature = "host-pg")]
pub(super) unsafe fn delete_ranks(seg: &mut CSiftSegment, sb: u32, dead: &[u64]) -> Result<(), SiftError> {
    unsafe {
        let l = seg_live_of(seg);
        crate::dispatch::host_try(|| {
            crate::bm25::sift_seg_mark_dirty(seg.index().as_ptr(), ptr::from_mut(&mut seg.entry).cast())
        })?;
        crate::dispatch::host_try(|| {
            crate::bm25::sift_live_clear(&*ptr::from_ref(&l).cast(), sb - seg.header().sb_lo, dead)
        })?;
        let dm = core::ptr::from_mut(docmap_rs(seg)?);
        (*dm).live_ok = false;
        (*dm).live_om_ok = false;
        note_sb_dirty(seg, sb);
    }
    Ok(())
}
#[cfg(feature = "host-pg")]
pub(super) unsafe fn delete_bits2(
    seg: &mut CSiftSegment,
    sb: u32,
    bits: &[u64],
    dead: &mut CSiftLive2Dead,
) -> Result<(), SiftError> {
    unsafe {
        let l = seg_live_of(seg);
        crate::dispatch::host_try(|| {
            crate::bm25::sift_seg_mark_dirty(seg.index().as_ptr(), ptr::from_mut(&mut seg.entry).cast())
        })?;
        let owner = core::ptr::from_mut(live2_rs(seg)?);
        let l2 = &mut *owner;
        crate::dispatch::host_try(|| {
            crate::bm25::sift_live2_clear(
                &*ptr::from_ref(&l).cast(),
                &*ptr::from_ref(&l2.h).cast(),
                sb - seg.header().sb_lo,
                bits,
                dead,
            )
        })?;
        l2.rok = false;
        l2.h.ndead += bits.len() as u32;
        l2.h.dead_dl += dead.dl;
        note_sb_dirty(seg, sb);
    }
    Ok(())
}
