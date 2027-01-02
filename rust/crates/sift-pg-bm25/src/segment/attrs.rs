use super::docmap::{docmap_rs, docref_rs};
use super::rows::{indexed_rs, sb_search_rs};
use super::{ATTR_POINT_MIN, ATTR_POINT_READS, seg_corrupt_err, seg_read_rs, window_grow};
use crate::dispatch::live::Cached;
use crate::guard::opt_slice;
use crate::host::alloc_typed;
use crate::seg_abi::OffsetMask;
use crate::seg_abi::{
    CDocMap, CSiftAttrBlock, CSiftAttrColHdr, CSiftAttrDirEntry, CSiftAttrRef, CSiftAttrTest, CSiftDocChunk,
    CSiftDocSBRef, CSiftSegment, SIFT_AT_EQ, SIFT_AT_GE, SIFT_AT_GT, SIFT_AT_IN, SIFT_AT_ISNULL, SIFT_AT_LE,
    SIFT_AT_LT, SIFT_AT_NE, SIFT_AT_NOT_IN, SIFT_AT_NOTNULL, SIFT_ATTR_MAXWIDTH, SIFT_ATTR_NOROWS, SIFT_ATTR_NOUNK,
    SIFT_ATTR_RAW, SIFT_AV_NULL, SIFT_AV_UNKNOWN, SIFT_BLK_PAGES, SIFT_KERN_PAD, SIFT_SB_PAGES, SIFT_SEGCACHE_ATTRDIR,
    SIFT_SEGFMT_ATTR, attr_row_bytes, segcache_get, segcache_has,
};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;

use sift_abi::sorted::set_meets_i64;
use sift_host::SiftError;
fn attr_dir_ref<'a>(seg: &mut CSiftSegment, dm: &'a mut CDocMap, i: i64, col: usize) -> Result<&'a [u8], SiftError> {
    let stride = if dm.azones { size_of::<CSiftAttrDirEntry>() } else { size_of::<CSiftAttrRef>() };
    let bytes = (dm.nsb as usize) * (dm.ncols as usize) * stride;
    let pos = ((i as usize) * (dm.ncols as usize) + col) * stride;
    let off = dm.dir_off + u64::from(dm.nsb) * (size_of::<CSiftDocSBRef>() as u64);
    unsafe {
        if !dm.adir.is_null() {
            return Ok(&opt_slice(dm.adir, bytes)[pos..pos + stride]);
        }
        if seg.uncached
            || (bytes > ATTR_POINT_MIN
                && dm.areads < ATTR_POINT_READS
                && !segcache_has(&seg.sr, SIFT_SEGCACHE_ATTRDIR, off, bytes))
        {
            dm.areads += 1;
            seg_read_rs(seg, off + pos as u64, stride, crate::guard::opt_slice_mut((&raw mut dm.atmp).cast(), stride))?;
            return Ok(opt_slice((&raw const dm.atmp).cast(), stride));
        }
        let Cached { hit, obj: dir, handle } = segcache_get(seg, SIFT_SEGCACHE_ATTRDIR, off, bytes)?;
        if !hit {
            seg_read_rs(seg, off, bytes, crate::guard::opt_slice_mut(dir.cast(), bytes))?;
            if let Some(pin) = handle {
                pin.ready();
            }
        }
        dm.adir = dir.cast();
        Ok(&opt_slice(dm.adir, bytes)[pos..pos + stride])
    }
}
crate::pg_safe_fns! {
fn attr_ref(seg: &mut CSiftSegment, dm: &mut CDocMap, i: i64, col: usize) -> Result<CSiftAttrRef, SiftError> {
        let p = attr_dir_ref(seg, dm, i, col)?;
        let a = ptr::read_unaligned(p.as_ptr().cast::<CSiftAttrRef>());
        if a.off < dm.recs_end
            || (a.len as usize) < size_of::<CSiftAttrColHdr>()
            || (a.off & 3) != 0
            || a.off.saturating_add(u64::from(a.len)) > dm.dir_off
        {
            return Err(seg_corrupt_err(seg, c"INCLUDE record is outside records."));
        }
        Ok(a)
    }
}
fn attr_load(seg: &mut CSiftSegment, dm: &mut CDocMap, col: usize) -> Result<CSiftAttrColHdr, SiftError> {
    let i = dm.cur;
    if dm.acur[col] == i {
        return Ok(dm.ahdr[col]);
    }
    dm.acur[col] = -1;
    unsafe {
        let a = attr_ref(seg, dm, i, col)?;
        if (a.len as usize) > dm.arecap[col] {
            let cap = (a.len as usize).max(4096);
            let old = crate::guard::opt_slice_mut(dm.arec[col].cast(), dm.arecap[col]);
            dm.arec[col] = window_grow::<u8>(seg.context(), old, cap, SIFT_KERN_PAD)?.as_mut_ptr().cast();
            dm.arecap[col] = cap;
        }
        let rec = crate::guard::opt_slice_mut(dm.arec[col], a.len as usize + SIFT_KERN_PAD);
        seg_read_rs(seg, a.off, a.len as usize, &mut rec[..a.len as usize])?;
        rec[a.len as usize..].fill(0);
        let h = ptr::read_unaligned(rec.as_ptr().cast::<CSiftAttrColHdr>());
        dm.ahdr[col] = h;
        if (h.flags & SIFT_ATTR_NOROWS) == 0 {
            if h.width == 0 || (h.width > SIFT_ATTR_MAXWIDTH && h.width != SIFT_ATTR_RAW) {
                return Err(seg_corrupt_err(seg, c"INCLUDE record has invalid width."));
            }
            if dm.arow[col].is_null() {
                dm.arow[col] =
                    alloc_typed::<u32>(seg.context(), SIFT_SB_PAGES, false, false)?.as_mut_ptr().cast::<u32>();
            }
            let arow = crate::guard::opt_slice_mut(dm.arow[col], SIFT_SB_PAGES);
            let ix = &*dm.ix;
            let mut off = size_of::<CSiftAttrColHdr>() as u64;
            for (p, slot) in arow.iter_mut().enumerate() {
                *slot = 0;
                if ix.rows[p].is_null() {
                    continue;
                }
                *slot = off as u32;
                off += attr_row_bytes(ix.rowlen[p] as usize, h.width);
            }
            if off > u64::from(a.len) {
                return Err(seg_corrupt_err(seg, c"INCLUDE record rows exceed record length."));
            }
        }
        dm.acur[col] = i;
        Ok(h)
    }
}
fn attr_test_pass(t: &CSiftAttrTest, state: u8, v: i64) -> bool {
    if state == SIFT_AV_UNKNOWN {
        return true;
    }
    if t.op == SIFT_AT_ISNULL {
        return state == SIFT_AV_NULL;
    }
    if state == SIFT_AV_NULL {
        return false;
    }
    let set: &[i64] = unsafe { opt_slice(t.set, t.nset.max(0) as usize) };
    match t.op {
        SIFT_AT_EQ => v == t.v,
        SIFT_AT_NE => v != t.v,
        SIFT_AT_LT => v < t.v,
        SIFT_AT_LE => v <= t.v,
        SIFT_AT_GT => v > t.v,
        SIFT_AT_GE => v >= t.v,
        SIFT_AT_IN => set_meets_i64(set, v, v),
        SIFT_AT_NOT_IN => !set.is_empty() && !set_meets_i64(set, v, v),
        _ => true,
    }
}
fn zone_fails(t: &CSiftAttrTest, lo: i64, hi: i64) -> bool {
    let empty = hi < lo;
    let set: &[i64] = unsafe { opt_slice(t.set, t.nset.max(0) as usize) };
    match t.op {
        SIFT_AT_EQ => empty || t.v < lo || t.v > hi,
        SIFT_AT_NE => empty || (lo == hi && t.v == lo),
        SIFT_AT_LT => empty || lo >= t.v,
        SIFT_AT_LE => empty || lo > t.v,
        SIFT_AT_GT => empty || hi <= t.v,
        SIFT_AT_GE => empty || hi < t.v,
        SIFT_AT_IN => empty || !set_meets_i64(set, lo, hi),
        SIFT_AT_NOT_IN => empty || set.is_empty() || (lo == hi && set_meets_i64(set, lo, lo)),
        SIFT_AT_NOTNULL => empty,
        _ => false,
    }
}
pub(crate) fn attr_block_get(a: &CSiftAttrBlock, pg: usize, slot: c_int) -> (u8, i64) {
    let row = a.row[pg];
    let nslots = a.nslots[pg];
    if row.is_null() || slot < 0 || slot >= nslots || a.norows {
        return (SIFT_AV_UNKNOWN, 0);
    }
    let bytes = unsafe { opt_slice(row, attr_row_bytes(nslots as usize, a.width as u8) as usize) };
    if a.width == c_int::from(SIFT_ATTR_RAW) {
        let s = slot as usize;
        let v = i64::from_ne_bytes(bytes[s * 8..s * 8 + 8].try_into().unwrap_or([0; 8]));
        (bytes[(nslots as usize) * 8 + s], v)
    } else {
        let bit_pos = (slot as u64) * (a.width as u64);
        let byte = (bit_pos >> 3) as usize;
        let mut tmp = [0u8; 8];
        let take = 8.min(bytes.len() - byte);
        tmp[..take].copy_from_slice(&bytes[byte..byte + take]);
        match (u64::from_ne_bytes(tmp) >> (bit_pos & 7)) & ((1u64 << (a.width as u32)) - 1) {
            0 => (SIFT_AV_NULL, 0),
            c if c == a.unk => (SIFT_AV_UNKNOWN, 0),
            c => (0, (a.base as u64).wrapping_add(c).wrapping_sub(1) as i64),
        }
    }
}
/* ---- Direct infallible exports ---- */
pub fn sift_seg_attr_page_mask(
    ab: Option<&CSiftAttrBlock>,
    pg: c_int,
    test: &CSiftAttrTest,
    mask: &mut OffsetMask,
    mut unknown: Option<&mut OffsetMask>,
) {
    let pg = pg as usize;

    let Some(a) = ab.filter(|a| !a.row[pg].is_null()) else {
        if let Some(unknown) = unknown {
            for (word, &bits) in unknown.iter_mut().zip(mask.iter()) {
                *word |= bits;
            }
        }
        return;
    };

    for (k, word) in mask.iter_mut().enumerate() {
        let mut bits = *word;
        while bits != 0 {
            let bit = bits.trailing_zeros() as usize;
            let (state, value) = attr_block_get(a, pg, (k * 64 + bit) as i32);
            if state == SIFT_AV_UNKNOWN
                && let Some(ref mut unknown) = unknown
            {
                unknown[k] |= 1u64 << bit;
            }
            if !attr_test_pass(test, state, value) {
                *word &= !(1u64 << bit);
            }
            bits &= bits - 1;
        }
    }
}
pub(crate) fn attr_ncols(seg: &mut CSiftSegment) -> Result<c_int, SiftError> {
    if seg.fmt < SIFT_SEGFMT_ATTR {
        return Ok(0);
    }
    Ok(docmap_rs(seg)?.ncols as i32)
}
crate::pg_safe_fns! {
pub(crate) fn attr_excludes(s: &mut CSiftSegment, sb: u32, tests: &[CSiftAttrTest]) -> Result<bool, SiftError> {
        if s.fmt < SIFT_SEGFMT_ATTR {
            return Ok(false);
        }
        let dm = core::ptr::from_mut(docmap_rs(s)?);
        let i = sb_search_rs(s, &mut *dm, sb)?;
        if i == i64::from((*dm).nsb) || docref_rs(s, &mut *dm, i as u32)?.sb != sb {
            return Ok(false);
        }
        for t in tests {
            if t.col < 0 || (t.col as u32) >= (*dm).ncols {
                continue;
            }
            let h = if (*dm).azones {
                let p = attr_dir_ref(s, &mut *dm, i, t.col as usize)?;
                ptr::read_unaligned(p[size_of::<CSiftAttrRef>()..].as_ptr().cast::<CSiftAttrColHdr>())
            } else {
                let a = attr_ref(s, &mut *dm, i, t.col as usize)?;
                let mut hdr = CSiftAttrColHdr::default();
                seg_read_rs(
                    s,
                    a.off,
                    size_of::<CSiftAttrColHdr>(),
                    crate::guard::opt_slice_mut((&raw mut hdr).cast(), size_of::<CSiftAttrColHdr>()),
                )?;
                hdr
            };
            if (h.flags & (SIFT_ATTR_NOROWS | SIFT_ATTR_NOUNK)) == SIFT_ATTR_NOUNK {
                let hi = if h.width == SIFT_ATTR_RAW {
                    h.unk as i64
                } else if h.unk < 2 {
                    -1
                } else {
                    (h.base as u64).wrapping_add(h.unk).wrapping_sub(2) as i64
                };
                if zone_fails(t, h.base, hi) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
pub(crate) fn block_attr(
    s: &mut CSiftSegment,
    dc: &CSiftDocChunk,
    block: c_int,
    want: u32,
    col: c_int,
    ab: &mut CSiftAttrBlock,
) -> Result<(), SiftError> {
        let dm = core::ptr::from_mut(indexed_rs(s, dc)?);
        let h = attr_load(s, &mut *dm, col as usize)?;
        ab.base = h.base;
        ab.unk = h.unk;
        ab.width = c_int::from(h.width);
        ab.norows = (h.flags & SIFT_ATTR_NOROWS) != 0;
        let ix = &*(*dm).ix;
        let arow = if ab.norows { &[][..] } else { opt_slice((*dm).arow[col as usize], SIFT_SB_PAGES) };
        let arec = if ab.norows { &[][..] } else { opt_slice((*dm).arec[col as usize], (*dm).arecap[col as usize]) };
        for pg in 0..SIFT_BLK_PAGES {
            let page = (block as usize) * SIFT_BLK_PAGES + pg;
            ab.row[pg] = if !ab.norows && ((want >> pg) & 1) != 0 && !ix.rows[page].is_null() {
                &raw const arec[arow[page] as usize]
            } else {
                ptr::null()
            };
            ab.nslots[pg] = c_int::from(ix.rowlen[page]);
        }
        Ok(())
    }
}
