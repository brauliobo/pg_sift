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
pub(crate) fn sb_search_rs(seg: &mut CSiftSegment, dm: &mut CDocMap, sb: u32) -> Result<i64, SiftError> {
    let (mut lo, mut hi) = (0i64, i64::from(dm.nsb));
    if seg.uncached && dm.dir_first < dm.nsb {
        let end = (dm.dir_first + SIFT_DOCDIR_WINDOW).min(dm.nsb);
        let (first_sb, last_sb) = unsafe { ((*dm.dir).sb, (*dm.dir.add((end - dm.dir_first - 1) as usize)).sb) };
        if sb > last_sb {
            lo = i64::from(end);
        } else {
            hi = i64::from(dm.dir_first);
            if sb >= first_sb {
                lo = hi;
                hi = i64::from(end);
            }
        }
    }
    lo = sift_host::sort::try_partition_point_usize_err::<SiftError>(lo as usize, hi as usize, |mid| {
        Ok(docref_rs(seg, dm, mid as u32)?.sb < sb)
    })? as i64;
    Ok(lo)
}
pub(crate) fn loaded_rs<'a>(seg: &'a mut CSiftSegment, dc: &CSiftDocChunk) -> Result<&'a mut CDocMap, SiftError> {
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
pub(crate) fn indexed_rs<'a>(seg: &'a mut CSiftSegment, dc: &CSiftDocChunk) -> Result<&'a mut CDocMap, SiftError> {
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
fn expand_row_rs(dm: &mut CDocMap, page: usize) -> Result<(), SiftError> {
    if (dm.xslots as usize) > dm.xcap {
        let need = (dm.xslots as usize).max(4096);
        let old = unsafe { crate::guard::opt_slice_mut(dm.xdl.cast(), dm.xcap) };
        dm.xdl = window_grow::<u16>(unsafe { dm.mcxt.as_ref() }, old, need, 0)?.as_mut_ptr().cast();
        dm.xcap = need;
    }
    let (dst, src) = unsafe {
        let ix = &*dm.ix;
        let n = ix.rowlen[page] as usize;
        (
            crate::guard::opt_slice_mut(dm.xdl.add(ix.xoff[page] as usize), n),
            crate::guard::opt_slice(ix.rows[page], dl_row_bytes(dm.dlcode, n)),
        )
    };
    expand_dl_scalar(dst, src, dm.dlcode);
    dm.xdone[page / 64] |= 1u64 << (page % 64);
    Ok(())
}
pub(crate) fn dl_row_rs(dm: &mut CDocMap, page: usize) -> Result<&[u16], SiftError> {
    let (row, rowlen) = unsafe {
        let ix = &*dm.ix;
        let row = if dm.dlcode == 0 {
            ix.rows[page].cast()
        } else {
            if ((dm.xdone[page / 64] >> (page % 64)) & 1) == 0 {
                expand_row_rs(dm, page)?;
            }
            dm.xdl.add(ix.xoff[page] as usize).cast_const()
        };
        (row, usize::from(ix.rowlen[page]))
    };
    Ok(unsafe { crate::guard::opt_slice(row, rowlen) })
}
pub(crate) fn seg_docs_next_rs(seg: &mut CSiftSegment, sb: u32, dc: &mut CSiftDocChunk) -> Result<bool, SiftError> {
    let dm = core::ptr::from_mut(docmap_rs(seg)?);
    let dm_ref = unsafe { &mut *dm };
    let i =
        if dm_ref.cur >= 0 && sb == dm_ref.current.sb + 1 { dm_ref.cur + 1 } else { sb_search_rs(seg, dm_ref, sb)? };
    if i == i64::from(dm_ref.nsb) {
        return Ok(false);
    }
    load_sb_rs(seg, dm_ref, i)?;
    dc.sb = dm_ref.current.sb;
    dc.ndocs = dm_ref.current.ndocs;
    dc.pagemask = dm_ref.pagemask;
    dc.rank_base = docdir_rank(seg, dm_ref, i as u32)?;
    dc.dirty = sb_bit_dirty(seg, dc.sb)?;
    Ok(true)
}
pub(crate) fn seg_docs_rs(seg: &mut CSiftSegment, sb: u32, dc: &mut CSiftDocChunk) -> Result<bool, SiftError> {
    Ok(seg_docs_next_rs(seg, sb, dc)? && dc.sb == sb)
}
pub(crate) fn seg_sb_dirty_rs(seg: &mut CSiftSegment, sb: u32) -> Result<bool, SiftError> {
    let (lo, hi) = (seg.header().sb_lo, seg.header().sb_hi);
    if sb < lo || sb > hi {
        return Ok(false);
    }
    sb_bit_dirty(seg, sb)
}
pub(crate) fn seg_page_rs<'a>(
    seg: &'a mut CSiftSegment,
    dc: &CSiftDocChunk,
    page: usize,
    present: Option<&mut OffsetMask>,
) -> Result<Option<&'a [u16]>, SiftError> {
    let dm = indexed_rs(seg, dc)?;
    if ((dm.pagemask[page / 64] >> (page % 64)) & 1) == 0 {
        if let Some(present) = present {
            present.fill(0);
        }
        return Ok(None);
    }
    if let Some(present) = present {
        let om_sl = unsafe {
            let idx = usize::from((*dm.ix).maskidx[page]);
            crate::guard::opt_slice(dm.om.add(idx * SIFT_OFFMASK_WORDS), SIFT_OFFMASK_WORDS)
        };
        present.copy_from_slice(om_sl);
    }
    Ok(Some(dl_row_rs(dm, page)?))
}
pub(crate) fn field_block<'a>(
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
fn field_rows_rs<'a>(seg: &'a mut CSiftSegment, dm: &mut CDocMap, f: usize) -> Result<&'a [u16], SiftError> {
    if dm.fxsb[f] == dm.cur {
        return Ok(unsafe { crate::guard::opt_slice(dm.fxdl[f], dm.xslots as usize) });
    }
    let need = (dm.xslots as usize) + 16;
    if need > dm.fxcap[f] {
        let cap = need.max(4096);
        let old = unsafe { crate::guard::opt_slice_mut(dm.fxdl[f].cast(), dm.fxcap[f]) };
        dm.fxdl[f] = window_grow::<u16>(seg.context(), old, cap, 0)?.as_mut_ptr().cast();
        dm.fxcap[f] = cap;
    }
    let (ft, mut fref) = (unsafe { &*dm.ft }, CSiftFieldDlRef::default());
    let ref_off =
        ft.fdir_off + ((dm.cur as u64) * u64::from(ft.nfields) + (f as u64)) * (size_of::<CSiftFieldDlRef>() as u64);
    seg_read_rs(seg, ref_off, size_of::<CSiftFieldDlRef>(), unsafe {
        crate::guard::opt_slice_mut((&raw mut fref).cast(), size_of::<CSiftFieldDlRef>())
    })?;
    if fref.dlcode > 2 {
        return Err(seg_corrupt_err(seg, c"Field length record has invalid width code."));
    }
    if fref.len != 0 && (fref.off < dm.recs_end || fref.off.saturating_add(u64::from(fref.len)) > dm.dir_off) {
        return Err(seg_corrupt_err(seg, c"Field length record is outside records section."));
    }
    let (ix, mut bytes) = (unsafe { &*dm.ix }, 0u64);
    for p in 0..SIFT_SB_PAGES {
        if !ix.rows[p].is_null() {
            bytes += dl_row_bytes(c_int::from(fref.dlcode), ix.rowlen[p] as usize) as u64;
        }
    }
    if fref.len != 0 && u64::from(fref.len) != bytes {
        return Err(seg_corrupt_err(seg, c"Field length record byte size mismatch."));
    }
    unsafe { crate::guard::opt_slice_mut(dm.fxdl[f], need) }.fill(0);
    if fref.len > 0 {
        let fneed = (fref.len as usize) + 32;
        if fneed > dm.freccap {
            let cap = fneed.max(4096);
            let old = unsafe { crate::guard::opt_slice_mut(dm.frec.cast(), dm.freccap) };
            dm.frec = window_grow::<u8>(seg.context(), old, cap, 0)?.as_mut_ptr().cast();
            dm.freccap = cap;
        }
        seg_read_rs(seg, fref.off, fref.len as usize, unsafe {
            crate::guard::opt_slice_mut(dm.frec, fref.len as usize)
        })?;
        unsafe { crate::guard::opt_slice_mut(dm.frec.add(fref.len as usize), 32) }.fill(0);
        let mut row = dm.frec.cast_const();
        for p in 0..SIFT_SB_PAGES {
            if ix.rows[p].is_null() {
                continue;
            }
            let rlen = ix.rowlen[p] as usize;
            let nbytes = dl_row_bytes(c_int::from(fref.dlcode), rlen);
            let (dst, src) = unsafe {
                (
                    crate::guard::opt_slice_mut(dm.fxdl[f].add(ix.xoff[p] as usize), rlen),
                    crate::guard::opt_slice(row, nbytes),
                )
            };
            expand_dl_scalar(dst, src, c_int::from(fref.dlcode));
            row = unsafe { row.add(nbytes) };
        }
    }
    dm.fxsb[f] = dm.cur;
    Ok(unsafe { crate::guard::opt_slice(dm.fxdl[f], dm.xslots as usize) })
}
pub(crate) fn seg_block_dl_rs<'a>(
    seg: &'a mut CSiftSegment,
    dc: &CSiftDocChunk,
    block: usize,
    want: u32,
) -> Result<[Option<&'a [u16]>; SIFT_BLK_PAGES], SiftError> {
    const { assert!(64 % SIFT_BLK_PAGES == 0) };
    let dm = indexed_rs(seg, dc)?;
    let first = block * SIFT_BLK_PAGES;
    let present = (dm.pagemask[first / 64] >> (first % 64)) & ((1u64 << SIFT_BLK_PAGES) - 1);
    let hits = u64::from(want) & present;
    // Every expansion comes before the first borrow of a row: the first one may move the expanded rows.
    if dm.dlcode != 0 {
        let mut left = hits & !(dm.xdone[first / 64] >> (first % 64));
        while left != 0 {
            expand_row_rs(dm, first + left.trailing_zeros() as usize)?;
            left &= left - 1;
        }
    }
    let mut rows = [None; SIFT_BLK_PAGES];
    let ix = unsafe { &*dm.ix };
    let mut left = hits;
    while left != 0 {
        let pg = left.trailing_zeros() as usize;
        let page = first + pg;
        rows[pg] = Some(unsafe {
            let row =
                if dm.dlcode == 0 { ix.rows[page].cast() } else { dm.xdl.add(ix.xoff[page] as usize).cast_const() };
            crate::guard::opt_slice(row, usize::from(ix.rowlen[page]))
        });
        left &= left - 1;
    }
    Ok(rows)
}
pub(crate) fn seg_nfields_rs(seg: &mut CSiftSegment) -> Result<c_int, SiftError> {
    unsafe {
        if seg.fmt < crate::seg_abi::SIFT_SEGFMT_FIELDDL {
            return Ok(0);
        }
        let dm = docmap_rs(seg)?;
        let ft = dm.ft;
        Ok(if ft.is_null() { 0 } else { (*ft).nfields as c_int })
    }
}
pub(crate) fn seg_field_sums_rs(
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
