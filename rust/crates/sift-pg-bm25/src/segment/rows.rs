use super::docmap::{docdir_rank, docmap_rs, docref_rs, index_sb_rs, load_sb_rs, sb_bit_dirty};
use super::{seg_corrupt_err, seg_read_rs, window_grow};
use crate::seg_abi::{
    CDocMap, CSiftDocChunk, CSiftFieldDlRef, CSiftSegment, SIFT_BLK_PAGES, SIFT_DOCDIR_WINDOW, SIFT_SB_PAGES,
    dl_row_bytes,
};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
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
pub(crate) unsafe fn loaded_rs(seg: &mut CSiftSegment, dc: &CSiftDocChunk) -> Result<*mut CDocMap, SiftError> {
    unsafe {
        let dm = &mut *docmap_rs(seg)?;
        if dm.cur < 0 || dm.current.sb != dc.sb {
            let i = sb_search_rs(seg, dm, dc.sb)?;
            if i == i64::from(dm.nsb) || docref_rs(seg, dm, i as u32)?.sb != dc.sb {
                return Err(seg_corrupt_err(seg, c"Superblock has no docs."));
            }
            load_sb_rs(seg, dm, i)?;
        }
        Ok(dm)
    }
}
pub(crate) unsafe fn indexed_rs(seg: &mut CSiftSegment, dc: &CSiftDocChunk) -> Result<*mut CDocMap, SiftError> {
    unsafe {
        let dm = &mut *loaded_rs(seg, dc)?;
        index_sb_rs(seg, dm)?;
        Ok(dm)
    }
}
#[inline]
unsafe fn expand_dl_scalar(dst: *mut u16, src: *const u8, n: usize, code: c_int) {
    let (bytes, slots) = unsafe {
        (
            crate::guard::opt_slice(src, dl_row_bytes(code, n)),
            crate::guard::opt_slice_mut(dst.cast::<core::mem::MaybeUninit<u16>>(), n),
        )
    };
    for (slot, value) in slots.iter_mut().zip(sift_bm25::segment::expand_dl(bytes, n, code)) {
        slot.write(value);
    }
}
unsafe fn expand_row_rs(dm: &mut CDocMap, page: usize) -> Result<(), SiftError> {
    unsafe {
        if (dm.xslots as usize) > dm.xcap {
            let need = (dm.xslots as usize).max(4096);
            let mut raw = dm.xdl.cast::<u8>();
            window_grow(dm.mcxt.as_ref(), &mut raw, &mut dm.xcap, need, size_of::<u16>(), 0)?;
            dm.xdl = raw.cast();
        }
        let ix = &*dm.ix;
        expand_dl_scalar(dm.xdl.add(ix.xoff[page] as usize), ix.rows[page], ix.rowlen[page] as usize, dm.dlcode);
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
        let dm = &mut *docmap_rs(seg)?;
        let i = if dm.cur >= 0 && sb == dm.current.sb + 1 { dm.cur + 1 } else { sb_search_rs(seg, dm, sb)? };
        if i == i64::from(dm.nsb) {
            return Ok(false);
        }
        load_sb_rs(seg, dm, i)?;
        dc.sb = dm.current.sb;
        dc.ndocs = dm.current.ndocs;
        dc.pagemask = dm.pagemask;
        dc.rank_base = docdir_rank(seg, dm, i as u32)?;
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
pub(crate) unsafe fn seg_page_rs(
    seg: &mut CSiftSegment,
    dc: &CSiftDocChunk,
    page: usize,
    present: *mut u64,
    dl: *mut *const u16,
) -> Result<bool, SiftError> {
    unsafe {
        let dm = &mut *indexed_rs(seg, dc)?;
        if ((dm.pagemask[page / 64] >> (page % 64)) & 1) == 0 {
            if !present.is_null() {
                sift_pg_base::guard::opt_slice_mut(present, SIFT_OFFMASK_WORDS).fill(0);
            }
            sift_pg_base::guard::write_opt(dl, ptr::null());
            return Ok(false);
        }
        if !present.is_null() {
            let idx = usize::from((*dm.ix).maskidx[page]);
            sift_pg_base::guard::copy_opt(dm.om.add(idx * SIFT_OFFMASK_WORDS), present, SIFT_OFFMASK_WORDS);
        }
        if !dl.is_null() {
            *dl = dl_row_rs(dm, page)?.as_ptr();
        }
        Ok(true)
    }
}
pub(crate) unsafe fn seg_block_field_dl_rs(
    seg: &mut CSiftSegment,
    dc: &CSiftDocChunk,
    block: usize,
    want: u32,
    f: usize,
    rows: *mut *const u16,
) -> Result<(), SiftError> {
    unsafe {
        let block_rows = field_block(seg, dc, block, want, f)?;
        for (dst, row) in crate::guard::opt_slice_mut(rows, SIFT_BLK_PAGES).iter_mut().zip(block_rows) {
            *dst = row.map_or(ptr::null(), <[u16]>::as_ptr);
        }
    }
    Ok(())
}

pub(crate) unsafe fn field_block<'a>(
    seg: &'a mut CSiftSegment,
    dc: &CSiftDocChunk,
    block: usize,
    want: u32,
    f: usize,
) -> Result<[Option<&'a [u16]>; SIFT_BLK_PAGES], SiftError> {
    unsafe {
        let dm = &mut *indexed_rs(seg, dc)?;
        let all = field_rows_rs(seg, dm, f)?;
        let ix = &*dm.ix;
        let values = crate::guard::opt_slice(all, dm.xslots as usize);
        Ok(sift_bm25::walk_driver::field_dl_block(values, &ix.xoff, &ix.rowlen, &dm.pagemask, block, want))
    }
}
unsafe fn field_rows_rs(seg: &mut CSiftSegment, dm: &mut CDocMap, f: usize) -> Result<*const u16, SiftError> {
    if dm.fxsb[f] == dm.cur {
        return Ok(dm.fxdl[f]);
    }
    unsafe {
        let need = (dm.xslots as usize) + 16;
        if need > dm.fxcap[f] {
            let cap = need.max(4096);
            let mut raw = dm.fxdl[f].cast::<u8>();
            window_grow(seg.mcxt.as_ref(), &mut raw, &mut dm.fxcap[f], cap, size_of::<u16>(), 0)?;
            dm.fxdl[f] = raw.cast();
        }
        let (ft, mut fref) = (&*dm.ft, CSiftFieldDlRef::default());
        let ref_off = ft.fdir_off
            + ((dm.cur as u64) * u64::from(ft.nfields) + (f as u64)) * (size_of::<CSiftFieldDlRef>() as u64);
        seg_read_rs(seg, ref_off, size_of::<CSiftFieldDlRef>(), (&raw mut fref).cast())?;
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
        sift_pg_base::guard::opt_slice_mut(dm.fxdl[f], need).fill(0);
        if fref.len > 0 {
            let fneed = (fref.len as usize) + 32;
            if fneed > dm.freccap {
                let cap = fneed.max(4096);
                window_grow(seg.mcxt.as_ref(), &mut dm.frec, &mut dm.freccap, cap, 1, 0)?;
            }
            seg_read_rs(seg, fref.off, fref.len as usize, dm.frec.cast())?;
            sift_pg_base::guard::opt_slice_mut(dm.frec.add(fref.len as usize), 32).fill(0);
            let mut row = dm.frec.cast_const();
            for p in 0..SIFT_SB_PAGES {
                if ix.rows[p].is_null() {
                    continue;
                }
                let rlen = ix.rowlen[p] as usize;
                let dst = dm.fxdl[f].add(ix.xoff[p] as usize);
                if fref.dlcode == 0 {
                    sift_pg_base::guard::copy_opt(row.cast::<u16>(), dst, rlen);
                } else {
                    expand_dl_scalar(dst, row, rlen, c_int::from(fref.dlcode));
                }
                row = row.add(dl_row_bytes(c_int::from(fref.dlcode), rlen));
            }
        }
        dm.fxsb[f] = dm.cur;
        Ok(dm.fxdl[f])
    }
}
pub(crate) unsafe fn seg_block_dl_rs(
    seg: &mut CSiftSegment,
    dc: &CSiftDocChunk,
    block: usize,
    want: u32,
    rows: *mut *const u16,
) -> Result<(), SiftError> {
    unsafe {
        let dm = &mut *indexed_rs(seg, dc)?;
        for pg in 0..crate::seg_abi::SIFT_BLK_PAGES {
            let page = block * crate::seg_abi::SIFT_BLK_PAGES + pg;
            let hit = ((want >> pg) & 1) != 0 && ((dm.pagemask[page / 64] >> (page % 64)) & 1) != 0;
            *rows.add(pg) = if hit { dl_row_rs(dm, page)?.as_ptr() } else { ptr::null() };
        }
        Ok(())
    }
}
pub(crate) unsafe fn seg_nfields_rs(seg: &mut CSiftSegment) -> Result<c_int, SiftError> {
    unsafe {
        if seg.fmt < crate::seg_abi::SIFT_SEGFMT_FIELDDL {
            return Ok(0);
        }
        let dm = docmap_rs(seg)?;
        let ft = (*dm).ft;
        Ok(if ft.is_null() { 0 } else { (*ft).nfields as c_int })
    }
}
pub(crate) unsafe fn seg_field_sums_rs(
    seg: &mut CSiftSegment,
    sum_dl: &mut [u64; crate::seg_abi::SIFT_MAX_FIELDS],
) -> Result<(), SiftError> {
    unsafe {
        let dm = docmap_rs(seg)?;
        let ft = &*(*dm).ft;
        let n = ft.nfields as usize;
        sum_dl[..n].copy_from_slice(&ft.sum_dl[..n]);
        Ok(())
    }
}
