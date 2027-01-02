use super::{seg_corrupt_err, seg_read_rs, window_grow};
use crate::dispatch::io::pg_segcache_get_sr;
use crate::dispatch::live::CachePin;
use crate::dispatch::live::Cached;
use crate::host::{alloc_aligned, alloc_typed, check_interrupts_err, pg_alloc_res};
use crate::liveness::live2_rs;
use crate::seg_abi::{
    CDocIndex, CDocMap, CSiftAttrDirEntry, CSiftAttrRef, CSiftDocSBRef, CSiftFieldDlRef, CSiftFieldDlTrailer,
    CSiftSegment, SIFT_ATTR_HAS_FIELDDL, SIFT_ATTR_MAXCOLS, SIFT_ATTR_ZONES, SIFT_DIRTY_WINDOW, SIFT_DL_CODE_SHIFT,
    SIFT_DOCDIR_RANKS, SIFT_DOCDIR_WINDOW, SIFT_FIELDDL_MAGIC, SIFT_MAX_FIELDS, SIFT_MAX_OFFSET, SIFT_PAGEMASK_WORDS,
    SIFT_SB_PAGES, SIFT_SEC_DOCMAP, SIFT_SEG_DIRTY, SIFT_SEGFMT_ATTR, SIFT_SEGFMT_F21, SIFT_SEGFMT_FIELDDL,
    SIFT_SEGFMT_LIVEROWS, SIFT_SIMD_ALIGN, dl_row_bytes, live2_dirty_start, pc64, seg_corrupt_msg, seg_live_copy,
    seg_live_dirty, seg_live_of, seg_live2_dirty, seg_note_docdir_read, seg_sr_release,
};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_bm25::bitmap::{chunk_count, chunk_offsets, chunk_width};
use sift_bm25::varint::align4;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice_mut;
const SIFT_SEGCACHE_DOCDIR: c_int = 0;
unsafe extern "C" {
    static sift_docdir_min_sb: c_int;
}
crate::pg_safe_fns! {
fn read_docrefs(seg: &mut CSiftSegment, dm: &mut CDocMap, start: u32, n: u32) -> Result<(), SiftError> {
    let bytes = (n as usize) * size_of::<CSiftDocSBRef>();
    seg_read_rs(
        seg,
        dm.dir_off + u64::from(start) * (size_of::<CSiftDocSBRef>() as u64),
        bytes,
        crate::guard::opt_slice_mut(dm.dir.cast(), bytes),
    )?;
    seg_note_docdir_read(bytes);
    Ok(())
}
pub(crate) fn docref_rs(seg: &mut CSiftSegment, dm: &mut CDocMap, i: u32) -> Result<CSiftDocSBRef, SiftError> {
    if !seg.uncached {
        return Ok(crate::guard::opt_slice(dm.dir, dm.nsb as usize)[i as usize]);
    }
    if i < dm.dir_first || i - dm.dir_first >= SIFT_DOCDIR_WINDOW {
        dm.dir_first = (i / SIFT_DOCDIR_WINDOW) * SIFT_DOCDIR_WINDOW;
        let count = SIFT_DOCDIR_WINDOW.min(dm.nsb - dm.dir_first);
        read_docrefs(seg, dm, dm.dir_first, count)?;
    }
    Ok(crate::guard::opt_slice(dm.dir, SIFT_DOCDIR_WINDOW as usize)[(i - dm.dir_first) as usize])
}
}
fn docmap_read(seg: &mut CSiftSegment, dm: &mut CDocMap, handle: Option<CachePin>) -> Result<(), SiftError> {
    let (mut prev, mut rank) = (CSiftDocSBRef::default(), 0u64);
    let h = seg.header();
    let (lo, hi, ndocs, start) = (h.sb_lo, h.sb_hi, h.ndocs, h.sections[SIFT_SEC_DOCMAP].off);
    if !seg.uncached {
        read_docrefs(seg, dm, 0, dm.nsb)?;
    }
    let ranks_len = if seg.uncached { SIFT_DOCDIR_RANKS as usize } else { dm.nsb as usize + 1 };
    for i in 0..dm.nsb {
        let r = docref_rs(seg, dm, i)?;
        let min_off = if i > 0 { prev.off + 8 } else { start };
        if r.sb < lo
            || r.sb > hi
            || (i > 0 && r.sb <= prev.sb)
            || (r.off & 3) != 0
            || r.off < min_off
            || dm.recs_end < 8
            || r.off > dm.recs_end - 8
            || r.ndocs == 0
        {
            return Err(seg_corrupt_err(seg, c"DOCMAP entry is out of order."));
        }
        if i % dm.rank_step == 0 {
            unsafe { opt_slice_mut(dm.rank_base, ranks_len)[(i / dm.rank_step) as usize] = rank };
        }
        rank += u64::from(r.ndocs);
        prev = r;
        if i % SIFT_DOCDIR_WINDOW == 0 {
            check_interrupts_err()?;
        }
    }
    if rank != ndocs {
        return Err(seg_corrupt_err(seg, c"DOCMAP document count does not match header."));
    }
    if let Some(pin) = handle {
        pin.ready();
    }
    Ok(())
}
/// Points the document directory at the shared cache, or at private memory when the segment is small.
fn docdir_cached(seg: &mut CSiftSegment, dm: &mut CDocMap, nsb: u32) -> Result<(bool, Option<CachePin>), SiftError> {
    let n = nsb as usize;
    unsafe {
        if (nsb as c_int) < sift_docdir_min_sb {
            dm.dir = alloc_typed::<CSiftDocSBRef>(seg.context(), n, false, false)?.as_mut_ptr().cast::<CSiftDocSBRef>();
            dm.rank_base = alloc_typed::<u64>(seg.context(), n + 1, false, false)?.as_mut_ptr().cast::<u64>();
            return Ok((false, None));
        }
        let Cached { hit: cached, obj, handle } = pg_segcache_get_sr(
            &seg.sr,
            SIFT_SEGCACHE_DOCDIR,
            u64::from(seg.entry.header_blk),
            n * (size_of::<CSiftDocSBRef>() + size_of::<u64>()) + size_of::<u64>(),
            seg.context(),
        )?;
        dm.rank_base = obj.cast();
        dm.dir = dm.rank_base.add(n + 1).cast();
        #[cfg(feature = "host-pg")]
        if handle.is_some() {
            crate::entry::cache_api::pg_misc_stat_inc(if cached { 3 } else { 4 });
        }
        Ok((cached, handle))
    }
}
crate::pg_safe_fns! {
pub(super) fn docdir_rank(seg: &mut CSiftSegment, dm: &mut CDocMap, i: u32) -> Result<u64, SiftError> {
        let base = i / dm.rank_step;
        let mut at = base * dm.rank_step;
        let ranks_len = if seg.uncached { SIFT_DOCDIR_RANKS as usize } else { dm.nsb as usize + 1 };
        let mut rank = crate::guard::opt_slice(dm.rank_base, ranks_len)[base as usize];
        if dm.rank_step == 1 {
            return Ok(rank);
        }
        if at < dm.rank_at && dm.rank_at <= i {
            at = dm.rank_at;
            rank = dm.rank;
        }
        for cur in at..i {
            rank += u64::from(docref_rs(seg, dm, cur)?.ndocs);
        }
        dm.rank_at = i;
        dm.rank = rank;
        Ok(rank)
    }
}
pub(crate) fn docmap_rs(seg: &mut CSiftSegment) -> Result<&mut CDocMap, SiftError> {
    unsafe {
        if !seg.docmap.is_null() {
            return Ok({ &mut *seg.docmap });
        }
        let s = seg.header().sections[SIFT_SEC_DOCMAP];
        let (h_sb_lo, h_sb_hi) = (seg.header().sb_lo, seg.header().sb_hi);
        let raw_dm = alloc_typed::<CDocMap>(seg.context(), 1, true, false)?.as_mut_ptr().cast::<CDocMap>();
        let dm = &mut *raw_dm;
        dm.mcxt = crate::host::context_ptr(seg.context());
        let mut nsb = 0u32;
        seg_read_rs(
            seg,
            s.off + s.len - size_of::<u32>() as u64,
            size_of::<u32>(),
            crate::guard::opt_slice_mut((&raw mut nsb).cast(), size_of::<u32>()),
        )?;
        if u64::from(nsb) * (size_of::<CSiftDocSBRef>() as u64) + (size_of::<u32>() as u64) > s.len
            || nsb == 0
            || nsb > h_sb_hi - h_sb_lo + 1
        {
            return Err(seg_corrupt_err(seg, sift_bm25::damage::SUPERBLOCK_COUNT));
        }
        dm.nsb = nsb;
        dm.acur.fill(-1);
        dm.fxsb.fill(-1);
        if seg.fmt >= SIFT_SEGFMT_ATTR {
            let mut tail = [0u8; 16];
            let mut extra = 16u64;
            if s.len < 16 {
                return Err(seg_corrupt_err(seg, sift_bm25::damage::NO_ATTRIBUTE_TRAILER));
            }
            seg_read_rs(seg, s.off + s.len - 16, 16, &mut tail)?;
            dm.recs_end = u64::from_ne_bytes(tail[0..8].try_into().unwrap_or([0; 8]));
            let raw_ncols = u32::from_ne_bytes(tail[8..12].try_into().unwrap_or([0; 4]));
            dm.azones = (raw_ncols & SIFT_ATTR_ZONES) != 0;
            let has_fielddl = (seg.fmt >= SIFT_SEGFMT_FIELDDL && seg.fmt < SIFT_SEGFMT_F21)
                || (seg.fmt >= SIFT_SEGFMT_F21 && (raw_ncols & SIFT_ATTR_HAS_FIELDDL) != 0);
            dm.ncols = raw_ncols & !(SIFT_ATTR_ZONES | SIFT_ATTR_HAS_FIELDDL);
            if has_fielddl {
                dm.ft = alloc_typed::<CSiftFieldDlTrailer>(seg.context(), 1, false, false)?
                    .as_mut_ptr()
                    .cast::<CSiftFieldDlTrailer>();
                let ft_sz = size_of::<CSiftFieldDlTrailer>() as u64;
                if s.len < 16 + ft_sz {
                    return Err(seg_corrupt_err(seg, sift_bm25::damage::NO_FIELD_TRAILER));
                }
                seg_read_rs(
                    seg,
                    s.off + s.len - 16 - ft_sz,
                    ft_sz as usize,
                    crate::guard::opt_slice_mut(dm.ft.cast(), ft_sz as usize),
                )?;
                let ft = &*dm.ft;
                if ft.magic != SIFT_FIELDDL_MAGIC || ft.nfields == 0 || (ft.nfields as usize) > SIFT_MAX_FIELDS {
                    return Err(seg_corrupt_err(seg, sift_bm25::damage::FIELD_TRAILER));
                }
                let fdirlen = u64::from(nsb) * u64::from(ft.nfields) * (size_of::<CSiftFieldDlRef>() as u64);
                extra += ft_sz + fdirlen;
            }
            if (dm.ncols as usize) > SIFT_ATTR_MAXCOLS || (dm.ncols == 0 && seg.fmt < SIFT_SEGFMT_FIELDDL) {
                return Err(seg_corrupt_err(seg, sift_bm25::damage::ATTRIBUTE_COLUMNS));
            }
            let aent_sz = if dm.azones { size_of::<CSiftAttrDirEntry>() } else { size_of::<CSiftAttrRef>() } as u64;
            let adirlen = u64::from(nsb) * u64::from(dm.ncols) * aent_sz;
            let sbdirlen = u64::from(nsb) * (size_of::<CSiftDocSBRef>() as u64);
            if adirlen + sbdirlen + extra > s.len {
                return Err(seg_corrupt_err(seg, sift_bm25::damage::LONG_TRAILER));
            }
            dm.dir_off = s.off + s.len - extra - adirlen - sbdirlen;
            if dm.recs_end > dm.dir_off || (dm.recs_end & 3) != 0 {
                return Err(seg_corrupt_err(seg, sift_bm25::damage::RECORDS_END));
            }
            if !dm.ft.is_null() && (*dm.ft).fdir_off != dm.dir_off + sbdirlen + adirlen {
                return Err(seg_corrupt_err(seg, sift_bm25::damage::FIELD_DIRECTORY));
            }
        } else {
            dm.dir_off =
                s.off + s.len - (size_of::<u32>() as u64) - u64::from(nsb) * (size_of::<CSiftDocSBRef>() as u64);
            dm.recs_end = dm.dir_off;
        }
        dm.rank_step = 1;
        if seg.uncached {
            dm.dir = alloc_typed::<CSiftDocSBRef>(seg.context(), SIFT_DOCDIR_WINDOW as usize, false, false)?
                .as_mut_ptr()
                .cast::<CSiftDocSBRef>();
            dm.rank_base =
                alloc_typed::<u64>(seg.context(), SIFT_DOCDIR_RANKS as usize, false, false)?.as_mut_ptr().cast::<u64>();
            dm.dir_first = u32::MAX;
            dm.dirty_first = u32::MAX;
            dm.rank_step = nsb.div_ceil(SIFT_DOCDIR_RANKS);
            docmap_read(seg, dm, None)?;
        } else {
            let (cached, handle) = docdir_cached(seg, dm, nsb)?;
            if !cached {
                docmap_read(seg, dm, handle)?;
            }
        }
        dm.cur = -1;
        seg.docmap = raw_dm;
        seg_sr_release(&mut seg.sr);
        Ok(&mut *seg.docmap)
    }
}
pub(crate) fn index_sb_rs(seg: &mut CSiftSegment, dm: &mut CDocMap) -> Result<(), SiftError> {
    if dm.indexed {
        return Ok(());
    }
    unsafe {
        if dm.ix.is_null() {
            dm.ix = alloc_typed::<CDocIndex>(dm.mcxt.as_ref(), 1, true, false)?.as_mut_ptr().cast::<CDocIndex>();
        }
        let ix = &mut *dm.ix;
        let om_all = crate::guard::opt_slice(dm.om, SIFT_SB_PAGES * SIFT_OFFMASK_WORDS);
        let rec = crate::guard::opt_slice(dm.rec, dm.reclen as usize);
        let bad_len = || seg_corrupt_err(seg, c"DOCMAP record row bytes do not match record length.");
        let row0_off = dm.row0.addr().checked_sub(dm.rec.addr()).filter(|&o| o <= rec.len()).ok_or_else(bad_len)?;
        let mut rows_rem = &rec[row0_off..];
        let (mut k, mut ndocs, mut nslots) = (0usize, 0u32, 0u32);
        for p in 0..SIFT_SB_PAGES {
            ix.rows[p] = ptr::null();
            if ((dm.pagemask[p / 64] >> (p % 64)) & 1) == 0 {
                continue;
            }
            let om = &om_all[k * SIFT_OFFMASK_WORDS..][..dm.nwmax.max(0) as usize];
            let maxoff =
                om.iter().rposition(|&w| w != 0).map_or(0, |wd| wd * 64 + 64 - (om[wd].leading_zeros() as usize));
            if maxoff == 0 || maxoff > SIFT_MAX_OFFSET {
                return Err(seg_corrupt_err(seg, c"DOCMAP record has an empty or oversized page."));
            }
            let (_, rest) = rows_rem.split_at_checked(dl_row_bytes(dm.dlcode, maxoff)).ok_or_else(bad_len)?;
            ix.before[p] = ndocs;
            ix.maskidx[p] = k as u8;
            k += 1;
            ix.rows[p] = rows_rem.as_ptr();
            ix.rowlen[p] = maxoff as u16;
            ix.xoff[p] = nslots;
            nslots += ((maxoff + 15) & !15) as u32;
            rows_rem = rest;
            ndocs += om.iter().map(|&w| pc64(w)).sum::<u32>();
        }
        if ndocs != dm.current.ndocs {
            return Err(seg_corrupt_err(seg, c"DOCMAP record doc count does not match directory entry."));
        }
        if align4((rec.len() - rows_rem.len()) as u64) != dm.reclen {
            return Err(bad_len());
        }
        dm.xslots = nslots;
        dm.xdone.fill(0);
        dm.indexed = true;
    }
    Ok(())
}
pub(crate) fn load_sb_rs(seg: &mut CSiftSegment, dm: &mut CDocMap, i: i64) -> Result<(), SiftError> {
    if dm.cur == i {
        return Ok(());
    }
    unsafe {
        let r = docref_rs(seg, dm, i as u32)?;
        let end_off = if (i + 1) < i64::from(dm.nsb) { docref_rs(seg, dm, (i + 1) as u32)?.off } else { dm.recs_end };
        let len = end_off - r.off;
        dm.cur = -1;
        dm.indexed = false;
        if dm.om.is_null() {
            dm.om = alloc_aligned::<u64>(seg.context(), SIFT_SB_PAGES * SIFT_OFFMASK_WORDS, SIFT_SIMD_ALIGN, false)?
                .as_mut_ptr()
                .cast::<u64>();
        }
        if (len as usize) > dm.reccap {
            let cap = (len as usize).max(4096);
            let old = crate::guard::opt_slice_mut(dm.rec.cast(), dm.reccap);
            dm.rec = window_grow::<u8>(seg.context(), old, cap, 16)?.as_mut_ptr().cast();
            dm.reccap = cap;
        }
        let rec_bytes = crate::guard::opt_slice_mut(dm.rec, len as usize + 16);
        seg_read_rs(seg, r.off, len as usize, &mut rec_bytes[..len as usize])?;
        rec_bytes[len as usize..].fill(0);
        let h0_raw = u32::from_ne_bytes(rec_bytes[0..4].try_into().unwrap_or([0; 4]));
        let h1 = u32::from_ne_bytes(rec_bytes[4..8].try_into().unwrap_or([0; 4]));
        dm.dlcode = (h0_raw >> SIFT_DL_CODE_SHIFT) as i32;
        let h0 = h0_raw & ((1u32 << SIFT_DL_CODE_SHIFT) - 1);
        rec_bytes[0..4].copy_from_slice(&h0.to_ne_bytes());
        if h0 != r.ndocs || 8 + u64::from(h1) > len || h1 < 4 {
            let msg = std::ffi::CString::new(format!(
                "DOCMAP record of SB {} has {} docs and a chunk of {} bytes.",
                r.sb, h0, h1
            ))
            .unwrap_or_else(|_| c"DOCMAP record has invalid header or chunk length.".to_owned());
            seg_corrupt_msg(seg.index(), seg.entry.seg_gen, &msg)?;
        }
        if dm.dlcode > 2 {
            return Err(seg_corrupt_err(seg, c"DOCMAP record has invalid dl width code."));
        }
        let chunk = &rec_bytes[8..8 + h1 as usize];
        if chunk_count(chunk) != h0 {
            return Err(seg_corrupt_err(seg, c"DOCMAP chunk count does not match doc count."));
        }
        let pm = sift_bm25::segment::masks::docmap_pages(chunk)
            .map_err(|_| seg_corrupt_err(seg, c"DOCMAP page chunk is corrupt."))?;
        dm.pagemask.copy_from_slice(&pm[..SIFT_PAGEMASK_WORDS]);
        let np = dm.pagemask.iter().map(|&w| pc64(w) as usize).sum::<usize>();
        let om = crate::guard::opt_slice_mut(dm.om, SIFT_SB_PAGES * SIFT_OFFMASK_WORDS);
        if chunk_offsets(chunk, &pm, &mut om[..np * SIFT_OFFMASK_WORDS]) != np {
            return Err(seg_corrupt_err(seg, c"DOCMAP chunk offsets count mismatch."));
        }
        dm.np = np as i32;
        dm.nwmax = (chunk_width(chunk) as i32 + 7) / 8;
        dm.row0 = rec_bytes[align4(8 + u64::from(h1)) as usize..].as_ptr();
        dm.reclen = len;
        dm.current = r;
        dm.cur = i;
    }
    Ok(())
}
crate::pg_safe_fns! {
#[cfg(feature = "host-pg")]
pub(crate) fn note_sb_dirty(seg: &mut CSiftSegment, sb: u32) {
        let idx = sb - seg.header().sb_lo;
        if let Some(dm) = seg.docmap.as_mut() {
            dm.dirty_first = u32::MAX;
        }
        if !seg.live.is_null() {
            let nbytes = (seg.header().sb_hi - seg.header().sb_lo + 1).div_ceil(8) as usize;
            opt_slice_mut(seg.live.cast::<u8>(), nbytes)[(idx / 8) as usize] |= 1 << (idx % 8);
        }
    }
}
pub(super) fn sb_bit_dirty(seg: &mut CSiftSegment, sb: u32) -> Result<bool, SiftError> {
    if (seg.entry.flags & SIFT_SEG_DIRTY) == 0 {
        return Ok(false);
    }
    unsafe {
        let l = seg_live_of(seg);
        let idx = sb - seg.header().sb_lo;
        let byte = idx / 8;
        if seg.uncached {
            let dm = core::ptr::from_mut(docmap_rs(seg)?);
            if byte < (*dm).dirty_first || byte - (*dm).dirty_first >= SIFT_DIRTY_WINDOW {
                let start = if seg.fmt >= SIFT_SEGFMT_LIVEROWS { live2_dirty_start(&(*live2_rs(seg)?).h) } else { 8 };
                (*dm).dirty_first = (byte / SIFT_DIRTY_WINDOW) * SIFT_DIRTY_WINDOW;
                let nbytes = SIFT_DIRTY_WINDOW.min(l.nsb.div_ceil(8) - (*dm).dirty_first) as usize;
                seg_live_copy(&l, start + u64::from((*dm).dirty_first), &mut (&mut (*dm).dirty)[..nbytes])?;
            }
            return Ok((((*dm).dirty[(byte - (*dm).dirty_first) as usize] >> (idx % 8)) & 1) != 0);
        }
        let nbytes = l.nsb.div_ceil(8) as usize;
        if seg.live.is_null() {
            seg.live = pg_alloc_res(seg.context(), nbytes, false, false)?.as_mut_ptr().cast();
            let dst = opt_slice_mut(seg.live.cast(), nbytes);
            if seg.fmt >= SIFT_SEGFMT_LIVEROWS {
                let h = (*live2_rs(seg)?).h;
                seg_live2_dirty(&l, &h, dst)?;
            } else {
                seg_live_dirty(&l, dst)?;
            }
        }
        let b = crate::guard::opt_slice(seg.live.cast::<u8>(), nbytes)[byte as usize];
        Ok(((b >> (idx % 8)) & 1) != 0)
    }
}
