use super::docmap::{docdir_rank, docmap_rs, docref_rs, index_sb_rs, load_sb_rs, sb_bit_dirty};
use super::{seg_corrupt_err, seg_read_rs, window_grow};
use crate::seg_abi::{
    CDocMap, CSiftDocChunk, CSiftFieldDlRef, CSiftSegment, OffsetMask, SIFT_BLK_PAGES, SIFT_DOCDIR_WINDOW,
    SIFT_SB_PAGES, dl_row_bytes,
};
use core::ffi::c_int;
use core::mem::size_of;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_host::SiftError;
pub(crate) unsafe fn sb_search_rs(seg: &mut CSiftSegment, dm: &mut CDocMap, sb: u32) -> Result<i64, SiftError> {
    let (mut lo, mut hi) = (0i64, i64::from(dm.nsb));
    unsafe {
        if seg.uncached && dm.dir_first < dm.nsb {
            let end = (dm.dir_first + SIFT_DOCDIR_WINDOW).min(dm.nsb);
            let last_sb = (*dm.dir.add((end - dm.dir_first - 1) as usize)).sb;
            if sb > last_sb {
                lo = i64::from(end);
            } else {
                hi = i64::from(dm.dir_first);
                if sb >= (*dm.dir).sb {
                    lo = hi;
                    hi = i64::from(end);
                }
            }
        }
        lo = sift_host::sort::try_partition_point_usize_err::<SiftError>(lo as usize, hi as usize, |mid| {
            Ok(docref_rs(seg, dm, mid as u32)?.sb < sb)
        })? as i64;
    }
    Ok(lo)
}
pub(crate) unsafe fn loaded_rs<'a>(
    seg: &'a mut CSiftSegment,
    dc: &CSiftDocChunk,
) -> Result<&'a mut CDocMap, SiftError> {
    unsafe {
        let dm = core::ptr::from_mut(docmap_rs(seg)?);
        if (*dm).cur < 0 || (*dm).current.sb != dc.sb {
            let i = sb_search_rs(seg, &mut *dm, dc.sb)?;
            if i == i64::from((*dm).nsb) || docref_rs(seg, &mut *dm, i as u32)?.sb != dc.sb {
                return Err(seg_corrupt_err(seg, c"Superblock has no docs."));
            }
            load_sb_rs(seg, &mut *dm, i)?;
        }
        Ok(&mut *dm)
    }
}
pub(crate) unsafe fn indexed_rs<'a>(
    seg: &'a mut CSiftSegment,
    dc: &CSiftDocChunk,
) -> Result<&'a mut CDocMap, SiftError> {
    unsafe {
        let dm = core::ptr::from_mut(loaded_rs(seg, dc)?);
        index_sb_rs(seg, &mut *dm)?;
        Ok(&mut *dm)
    }
}
#[inline]
fn expand_dl_scalar(dst: &mut [u16], src: &[u8], code: c_int) {
    let n = dst.len();
    for (slot, value) in dst.iter_mut().zip(sift_bm25::segment::expand_dl(src, n, code)) {
        *slot = value;
    }
}
unsafe fn expand_row_rs(dm: &mut CDocMap, page: usize) -> Result<(), SiftError> {
    unsafe {
        if (dm.xslots as usize) > dm.xcap {
            let need = (dm.xslots as usize).max(4096);
            let old = crate::guard::opt_slice_mut(dm.xdl.cast(), dm.xcap);
            dm.xdl = window_grow::<u16>(dm.mcxt.as_ref(), old, need, 0)?.as_mut_ptr().cast();
            dm.xcap = need;
        }
        let ix = &*dm.ix;
        let n = ix.rowlen[page] as usize;
        expand_dl_scalar(
            crate::guard::opt_slice_mut(dm.xdl.add(ix.xoff[page] as usize), n),
            crate::guard::opt_slice(ix.rows[page], dl_row_bytes(dm.dlcode, n)),
            dm.dlcode,
        );
        dm.xdone[page / 64] |= 1u64 << (page % 64);
    }
    Ok(())
}
pub(crate) unsafe fn dl_row_rs(dm: &mut CDocMap, page: usize) -> Result<&[u16], SiftError> {
    unsafe {
        let ix = &*dm.ix;
        let row = if dm.dlcode == 0 {
            ix.rows[page].cast()
        } else {
            if ((dm.xdone[page / 64] >> (page % 64)) & 1) == 0 {
                expand_row_rs(dm, page)?;
            }
            dm.xdl.add(ix.xoff[page] as usize).cast_const()
        };
        Ok(crate::guard::opt_slice(row, usize::from(ix.rowlen[page])))
    }
}
pub(crate) unsafe fn seg_docs_next_rs(
    seg: &mut CSiftSegment,
    sb: u32,
    dc: &mut CSiftDocChunk,
) -> Result<bool, SiftError> {
    unsafe {
        let dm = core::ptr::from_mut(docmap_rs(seg)?);
        let i =
            if (*dm).cur >= 0 && sb == (*dm).current.sb + 1 { (*dm).cur + 1 } else { sb_search_rs(seg, &mut *dm, sb)? };
        if i == i64::from((*dm).nsb) {
            return Ok(false);
        }
        load_sb_rs(seg, &mut *dm, i)?;
        dc.sb = (*dm).current.sb;
        dc.ndocs = (*dm).current.ndocs;
        dc.pagemask = (*dm).pagemask;
        dc.rank_base = docdir_rank(seg, &mut *dm, i as u32)?;
        dc.dirty = sb_bit_dirty(seg, dc.sb)?;
        Ok(true)
    }
}
pub(crate) unsafe fn seg_docs_rs(seg: &mut CSiftSegment, sb: u32, dc: &mut CSiftDocChunk) -> Result<bool, SiftError> {
    Ok(unsafe { seg_docs_next_rs(seg, sb, dc)? } && dc.sb == sb)
}
pub(crate) unsafe fn seg_sb_dirty_rs(seg: &mut CSiftSegment, sb: u32) -> Result<bool, SiftError> {
    unsafe {
        let (lo, hi) = (seg.header().sb_lo, seg.header().sb_hi);
        if sb < lo || sb > hi {
            return Ok(false);
        }
        sb_bit_dirty(seg, sb)
    }
}
pub(crate) unsafe fn seg_page_rs<'a>(
    seg: &'a mut CSiftSegment,
    dc: &CSiftDocChunk,
    page: usize,
    present: Option<&mut OffsetMask>,
) -> Result<Option<&'a [u16]>, SiftError> {
    unsafe {
        let dm = core::ptr::from_mut(indexed_rs(seg, dc)?);
        if (((*dm).pagemask[page / 64] >> (page % 64)) & 1) == 0 {
            if let Some(present) = present {
                present.fill(0);
            }
            return Ok(None);
        }
        if let Some(present) = present {
            let idx = usize::from((*(*dm).ix).maskidx[page]);
            present
                .copy_from_slice(crate::guard::opt_slice((*dm).om.add(idx * SIFT_OFFMASK_WORDS), SIFT_OFFMASK_WORDS));
        }
        Ok(Some(dl_row_rs(&mut *dm, page)?))
    }
}
pub(crate) unsafe fn field_block<'a>(
    seg: &'a mut CSiftSegment,
    dc: &CSiftDocChunk,
    block: usize,
    want: u32,
    f: usize,
) -> Result<[Option<&'a [u16]>; SIFT_BLK_PAGES], SiftError> {
    unsafe {
        let dm = core::ptr::from_mut(indexed_rs(seg, dc)?);
        let all = core::ptr::from_ref(field_rows_rs(seg, &mut *dm, f)?);
        let ix = &*(*dm).ix;
        Ok(sift_bm25::walk_driver::field_dl_block(&*all, &ix.xoff, &ix.rowlen, &(*dm).pagemask, block, want))
    }
}
unsafe fn field_rows_rs<'a>(seg: &'a mut CSiftSegment, dm: &mut CDocMap, f: usize) -> Result<&'a [u16], SiftError> {
    if dm.fxsb[f] == dm.cur {
        return Ok(unsafe { crate::guard::opt_slice(dm.fxdl[f], dm.xslots as usize) });
    }
    unsafe {
        let need = (dm.xslots as usize) + 16;
        if need > dm.fxcap[f] {
            let cap = need.max(4096);
            let old = crate::guard::opt_slice_mut(dm.fxdl[f].cast(), dm.fxcap[f]);
            dm.fxdl[f] = window_grow::<u16>(seg.context(), old, cap, 0)?.as_mut_ptr().cast();
            dm.fxcap[f] = cap;
        }
        let (ft, mut fref) = (&*dm.ft, CSiftFieldDlRef::default());
        let ref_off = ft.fdir_off
            + ((dm.cur as u64) * u64::from(ft.nfields) + (f as u64)) * (size_of::<CSiftFieldDlRef>() as u64);
        seg_read_rs(
            seg,
            ref_off,
            size_of::<CSiftFieldDlRef>(),
            crate::guard::opt_slice_mut((&raw mut fref).cast(), size_of::<CSiftFieldDlRef>()),
        )?;
        if fref.dlcode > 2 {
            return Err(seg_corrupt_err(seg, c"Field length record has invalid width code."));
        }
        if fref.len != 0 && (fref.off < dm.recs_end || fref.off.saturating_add(u64::from(fref.len)) > dm.dir_off) {
            return Err(seg_corrupt_err(seg, c"Field length record is outside records section."));
        }
        let (ix, mut bytes) = (&*dm.ix, 0u64);
        for p in 0..SIFT_SB_PAGES {
            if !ix.rows[p].is_null() {
                bytes += dl_row_bytes(c_int::from(fref.dlcode), ix.rowlen[p] as usize) as u64;
            }
        }
        if fref.len != 0 && u64::from(fref.len) != bytes {
            return Err(seg_corrupt_err(seg, c"Field length record byte size mismatch."));
        }
        crate::guard::opt_slice_mut(dm.fxdl[f], need).fill(0);
        if fref.len > 0 {
            let fneed = (fref.len as usize) + 32;
            if fneed > dm.freccap {
                let cap = fneed.max(4096);
                let old = crate::guard::opt_slice_mut(dm.frec.cast(), dm.freccap);
                dm.frec = window_grow::<u8>(seg.context(), old, cap, 0)?.as_mut_ptr().cast();
                dm.freccap = cap;
            }
            seg_read_rs(seg, fref.off, fref.len as usize, crate::guard::opt_slice_mut(dm.frec, fref.len as usize))?;
            crate::guard::opt_slice_mut(dm.frec.add(fref.len as usize), 32).fill(0);
            let mut row = dm.frec.cast_const();
            for p in 0..SIFT_SB_PAGES {
                if ix.rows[p].is_null() {
                    continue;
                }
                let rlen = ix.rowlen[p] as usize;
                let dst = crate::guard::opt_slice_mut(dm.fxdl[f].add(ix.xoff[p] as usize), rlen);
                if fref.dlcode == 0 {
                    dst.copy_from_slice(crate::guard::opt_slice(row.cast::<u16>(), rlen));
                } else {
                    expand_dl_scalar(
                        dst,
                        crate::guard::opt_slice(row, dl_row_bytes(c_int::from(fref.dlcode), rlen)),
                        c_int::from(fref.dlcode),
                    );
                }
                row = row.add(dl_row_bytes(c_int::from(fref.dlcode), rlen));
            }
        }
        dm.fxsb[f] = dm.cur;
        Ok(crate::guard::opt_slice(dm.fxdl[f], dm.xslots as usize))
    }
}
pub(crate) unsafe fn seg_block_dl_rs<'a>(
    seg: &'a mut CSiftSegment,
    dc: &CSiftDocChunk,
    block: usize,
    want: u32,
) -> Result<[Option<&'a [u16]>; SIFT_BLK_PAGES], SiftError> {
    unsafe {
        let dm = core::ptr::from_mut(indexed_rs(seg, dc)?);
        let mut rows = [None; SIFT_BLK_PAGES];
        for pg in 0..SIFT_BLK_PAGES {
            let page = block * SIFT_BLK_PAGES + pg;
            let hit = ((want >> pg) & 1) != 0 && (((*dm).pagemask[page / 64] >> (page % 64)) & 1) != 0;
            if hit {
                let _ = dl_row_rs(&mut *dm, page)?;
            }
        }
        for pg in 0..SIFT_BLK_PAGES {
            let page = block * SIFT_BLK_PAGES + pg;
            let hit = ((want >> pg) & 1) != 0 && (((*dm).pagemask[page / 64] >> (page % 64)) & 1) != 0;
            if hit {
                let ix = &*(*dm).ix;
                let row = if (*dm).dlcode == 0 {
                    ix.rows[page].cast()
                } else {
                    (*dm).xdl.add(ix.xoff[page] as usize).cast_const()
                };
                rows[pg] = Some(crate::guard::opt_slice(row, usize::from(ix.rowlen[page])));
            }
        }
        Ok(rows)
    }
}
pub(crate) unsafe fn seg_nfields_rs(seg: &mut CSiftSegment) -> Result<c_int, SiftError> {
    unsafe {
        if seg.fmt < crate::seg_abi::SIFT_SEGFMT_FIELDDL {
            return Ok(0);
        }
        let dm = docmap_rs(seg)?;
        let ft = dm.ft;
        Ok(if ft.is_null() { 0 } else { (*ft).nfields as c_int })
    }
}
pub(crate) unsafe fn seg_field_sums_rs(
    seg: &mut CSiftSegment,
    sum_dl: &mut [u64; crate::seg_abi::SIFT_MAX_FIELDS],
) -> Result<(), SiftError> {
    unsafe {
        let dm = docmap_rs(seg)?;
        let ft = &*dm.ft;
        let n = ft.nfields as usize;
        sum_dl[..n].copy_from_slice(&ft.sum_dl[..n]);
        Ok(())
    }
}
