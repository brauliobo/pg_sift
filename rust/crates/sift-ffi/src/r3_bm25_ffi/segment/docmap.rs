//! DOCMAP loading, superblock indexing, and dirty-bit inspection.

use crate::r3_bm25_ffi::status::status_ok;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_bm25::varint::align4;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::r3_bm25_ffi::host::{check_interrupts, r3_host_alloc};
use crate::r3_bm25_ffi::liveness::live2_rs;
use crate::r3_bm25_ffi::seg_abi::{
    CDocIndex, CDocMap, CSiftAttrDirEntry, CSiftAttrRef, CSiftDocSBRef, CSiftFieldDlRef,
    CSiftFieldDlTrailer, CSiftSegment, SIFT_ATTR_HAS_FIELDDL, SIFT_ATTR_MAXCOLS, SIFT_ATTR_ZONES,
    SIFT_DIRTY_WINDOW, SIFT_DL_CODE_SHIFT, SIFT_DOCDIR_RANKS, SIFT_DOCDIR_WINDOW,
    SIFT_FIELDDL_MAGIC, SIFT_MAX_FIELDS, SIFT_MAX_OFFSET, SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES,
    SIFT_SEC_DOCMAP, SIFT_SEG_DIRTY, SIFT_SEGFMT_ATTR, SIFT_SEGFMT_F21, SIFT_SEGFMT_FIELDDL,
    SIFT_SEGFMT_LIVEROWS, SIFT_SIMD_ALIGN, dl_row_bytes, live2_dirty_start, pc64,
    r3_seg_chunk_inspect, r3_seg_corrupt_msg, r3_seg_docdir_get, r3_seg_docdir_ready,
    r3_seg_live_copy, r3_seg_live_dirty, r3_seg_live2_dirty, r3_seg_note_docdir_read,
    r3_seg_sr_release, seg_live_of,
};

use super::{seg_corrupt, seg_read_rs, window_grow};

unsafe fn read_docrefs(
    seg: &mut CSiftSegment,
    dm: &mut CDocMap,
    start: u32,
    n: u32,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let bytes = (n as usize) * size_of::<CSiftDocSBRef>();
    // SAFETY: `dm.dir` holds at least `n` entries.
    unsafe {
        seg_read_rs(
            seg,
            dm.dir_off + u64::from(start) * (size_of::<CSiftDocSBRef>() as u64),
            bytes,
            dm.dir.cast(),
            err,
        )?;
        r3_seg_note_docdir_read(bytes);
    }
    Ok(())
}

pub(crate) unsafe fn docref_rs(
    seg: &mut CSiftSegment,
    dm: &mut CDocMap,
    i: u32,
    err: *mut SiftErrBuf,
) -> Result<CSiftDocSBRef, SiftStatus> {
    // SAFETY: `dm.dir` is allocated for `nsb` (cached) or `SIFT_DOCDIR_WINDOW` (uncached).
    unsafe {
        if !seg.uncached {
            return Ok(*dm.dir.add(i as usize));
        }
        if i < dm.dir_first || i - dm.dir_first >= SIFT_DOCDIR_WINDOW {
            dm.dir_first = (i / SIFT_DOCDIR_WINDOW) * SIFT_DOCDIR_WINDOW;
            let count = SIFT_DOCDIR_WINDOW.min(dm.nsb - dm.dir_first);
            read_docrefs(seg, dm, dm.dir_first, count, err)?;
        }
        Ok(*dm.dir.add((i - dm.dir_first) as usize))
    }
}

unsafe fn docmap_read(
    seg: &mut CSiftSegment,
    dm: &mut CDocMap,
    handle: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let mut prev = CSiftDocSBRef::default();
    let mut rank = 0u64;
    // SAFETY: `seg.hdr` and `dm` arrays are valid.
    unsafe {
        let h = &*seg.hdr;
        if !seg.uncached {
            read_docrefs(seg, dm, 0, dm.nsb, err)?;
        }
        for i in 0..dm.nsb {
            let r = docref_rs(seg, dm, i, err)?;
            let min_off = if i > 0 {
                prev.off + 8
            } else {
                h.sections[SIFT_SEC_DOCMAP].off
            };
            if r.sb < h.sb_lo
                || r.sb > h.sb_hi
                || (i > 0 && r.sb <= prev.sb)
                || (r.off & 3) != 0
                || r.off < min_off
                || dm.recs_end < 8
                || r.off > dm.recs_end - 8
                || r.ndocs == 0
            {
                return Err(seg_corrupt(seg, c"DOCMAP entry is out of order.", err));
            }
            if i % dm.rank_step == 0 {
                *dm.rank_base.add((i / dm.rank_step) as usize) = rank;
            }
            rank += u64::from(r.ndocs);
            prev = r;
            if i % SIFT_DOCDIR_WINDOW == 0 {
                check_interrupts(err)?;
            }
        }
        if rank != h.ndocs {
            return Err(seg_corrupt(
                seg,
                c"DOCMAP document count does not match header.",
                err,
            ));
        }
        r3_seg_docdir_ready(handle);
    }
    Ok(())
}

pub(super) unsafe fn docdir_rank(
    seg: &mut CSiftSegment,
    dm: &mut CDocMap,
    i: u32,
    err: *mut SiftErrBuf,
) -> Result<u64, SiftStatus> {
    let base = i / dm.rank_step;
    let mut at = base * dm.rank_step;
    // SAFETY: `dm.rank_base` has `nsb.div_ceil(rank_step)` entries.
    let mut rank = unsafe { *dm.rank_base.add(base as usize) };
    if dm.rank_step == 1 {
        return Ok(rank);
    }
    if at < dm.rank_at && dm.rank_at <= i {
        at = dm.rank_at;
        rank = dm.rank;
    }
    while at < i {
        // SAFETY: forwarded from caller.
        rank += u64::from(unsafe { docref_rs(seg, dm, at, err)? }.ndocs);
        at += 1;
    }
    dm.rank_at = i;
    dm.rank = rank;
    Ok(rank)
}

pub(crate) unsafe fn docmap_rs(
    seg: &mut CSiftSegment,
    err: *mut SiftErrBuf,
) -> Result<*mut CDocMap, SiftStatus> {
    if !seg.docmap.is_null() {
        return Ok(seg.docmap);
    }
    // SAFETY: `seg` and `seg.hdr` are valid.
    unsafe {
        let s = (*seg.hdr).sections[SIFT_SEC_DOCMAP];
        let h_sb_lo = (*seg.hdr).sb_lo;
        let h_sb_hi = (*seg.hdr).sb_hi;
        let raw_dm =
            crate::r3_bm25_ffi::host::host_alloc_typed::<CDocMap>(seg.mcxt, 1, true, false, err)?;
        let dm = &mut *raw_dm;
        dm.mcxt = seg.mcxt;
        let mut nsb = 0u32;
        seg_read_rs(
            seg,
            s.off + s.len - size_of::<u32>() as u64,
            size_of::<u32>(),
            (&raw mut nsb).cast(),
            err,
        )?;
        if u64::from(nsb) * (size_of::<CSiftDocSBRef>() as u64) + (size_of::<u32>() as u64) > s.len
            || nsb == 0
            || nsb > h_sb_hi - h_sb_lo + 1
        {
            return Err(seg_corrupt(
                seg,
                c"DOCMAP lists an invalid number of SBs.",
                err,
            ));
        }
        dm.nsb = nsb;
        dm.acur.fill(-1);
        dm.fxsb.fill(-1);
        if seg.fmt >= SIFT_SEGFMT_ATTR {
            let mut tail = [0u8; 16];
            let mut extra = 16u64;
            if s.len < 16 {
                return Err(seg_corrupt(seg, c"DOCMAP has no INCLUDE trailer.", err));
            }
            seg_read_rs(seg, s.off + s.len - 16, 16, tail.as_mut_ptr().cast(), err)?;
            dm.recs_end = u64::from_ne_bytes(tail[0..8].try_into().unwrap_or([0; 8]));
            let raw_ncols = u32::from_ne_bytes(tail[8..12].try_into().unwrap_or([0; 4]));
            dm.azones = (raw_ncols & SIFT_ATTR_ZONES) != 0;
            let has_fielddl = (seg.fmt >= SIFT_SEGFMT_FIELDDL && seg.fmt < SIFT_SEGFMT_F21)
                || (seg.fmt >= SIFT_SEGFMT_F21 && (raw_ncols & SIFT_ATTR_HAS_FIELDDL) != 0);
            dm.ncols = raw_ncols & !(SIFT_ATTR_ZONES | SIFT_ATTR_HAS_FIELDDL);
            if has_fielddl {
                dm.ft = crate::r3_bm25_ffi::host::host_alloc_typed::<CSiftFieldDlTrailer>(
                    seg.mcxt, 1, false, false, err,
                )?;
                let ft_sz = size_of::<CSiftFieldDlTrailer>() as u64;
                if s.len < 16 + ft_sz {
                    return Err(seg_corrupt(
                        seg,
                        c"DOCMAP has no field length trailer.",
                        err,
                    ));
                }
                seg_read_rs(
                    seg,
                    s.off + s.len - 16 - ft_sz,
                    ft_sz as usize,
                    dm.ft.cast(),
                    err,
                )?;
                let ft = &*dm.ft;
                if ft.magic != SIFT_FIELDDL_MAGIC
                    || ft.nfields == 0
                    || (ft.nfields as usize) > SIFT_MAX_FIELDS
                {
                    return Err(seg_corrupt(
                        seg,
                        c"DOCMAP field length trailer is invalid.",
                        err,
                    ));
                }
                let fdirlen =
                    u64::from(nsb) * u64::from(ft.nfields) * (size_of::<CSiftFieldDlRef>() as u64);
                extra += ft_sz + fdirlen;
            }
            if (dm.ncols as usize) > SIFT_ATTR_MAXCOLS
                || (dm.ncols == 0 && seg.fmt < SIFT_SEGFMT_FIELDDL)
            {
                return Err(seg_corrupt(
                    seg,
                    c"DOCMAP lists invalid INCLUDE columns.",
                    err,
                ));
            }
            let aent_sz = if dm.azones {
                size_of::<CSiftAttrDirEntry>()
            } else {
                size_of::<CSiftAttrRef>()
            } as u64;
            let adirlen = u64::from(nsb) * u64::from(dm.ncols) * aent_sz;
            let sbdirlen = u64::from(nsb) * (size_of::<CSiftDocSBRef>() as u64);
            if adirlen + sbdirlen + extra > s.len {
                return Err(seg_corrupt(
                    seg,
                    c"DOCMAP trailer exceeds section length.",
                    err,
                ));
            }
            dm.dir_off = s.off + s.len - extra - adirlen - sbdirlen;
            if dm.recs_end > dm.dir_off || (dm.recs_end & 3) != 0 {
                return Err(seg_corrupt(
                    seg,
                    c"DOCMAP INCLUDE records end offset is invalid.",
                    err,
                ));
            }
            if !dm.ft.is_null() && (*dm.ft).fdir_off != dm.dir_off + sbdirlen + adirlen {
                return Err(seg_corrupt(
                    seg,
                    c"DOCMAP field length directory offset is invalid.",
                    err,
                ));
            }
        } else {
            dm.dir_off = s.off + s.len
                - (size_of::<u32>() as u64)
                - u64::from(nsb) * (size_of::<CSiftDocSBRef>() as u64);
            dm.recs_end = dm.dir_off;
        }
        dm.rank_step = 1;
        if seg.uncached {
            dm.dir = crate::r3_bm25_ffi::host::host_alloc_typed::<CSiftDocSBRef>(
                seg.mcxt,
                SIFT_DOCDIR_WINDOW as usize,
                false,
                false,
                err,
            )?;
            dm.rank_base = crate::r3_bm25_ffi::host::host_alloc_typed::<u64>(
                seg.mcxt,
                SIFT_DOCDIR_RANKS as usize,
                false,
                false,
                err,
            )?;
            dm.dir_first = u32::MAX;
            dm.dirty_first = u32::MAX;
            dm.rank_step = nsb.div_ceil(SIFT_DOCDIR_RANKS);
            docmap_read(seg, dm, ptr::null_mut(), err)?;
        } else {
            let mut handle: *mut c_void = ptr::null_mut();
            let mut hit = false;
            status_ok(r3_seg_docdir_get(
                seg,
                nsb,
                &raw mut dm.dir,
                &raw mut dm.rank_base,
                &raw mut handle,
                &raw mut hit,
                err,
            ))?;
            if !hit {
                docmap_read(seg, dm, handle, err)?;
            }
        }
        dm.cur = -1;
        seg.docmap = raw_dm.cast();
        r3_seg_sr_release(&raw mut seg.sr);
        Ok(seg.docmap)
    }
}

pub(crate) unsafe fn index_sb_rs(
    seg: &mut CSiftSegment,
    dm: &mut CDocMap,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    if dm.indexed {
        return Ok(());
    }
    // SAFETY: `dm.om` and `dm.row0` are valid from `load_sb_rs`.
    unsafe {
        if dm.ix.is_null() {
            dm.ix = crate::r3_bm25_ffi::host::host_alloc_typed::<CDocIndex>(
                dm.mcxt, 1, false, false, err,
            )?;
        }
        let ix = &mut *dm.ix;
        let mut row = dm.row0;
        let mut k = 0usize;
        let mut ndocs = 0u32;
        let mut nslots = 0u32;
        for p in 0..SIFT_SB_PAGES {
            ix.rows[p] = ptr::null();
            if ((dm.pagemask[p / 64] >> (p % 64)) & 1) == 0 {
                continue;
            }
            let om = dm.om.add(k * SIFT_OFFMASK_WORDS);
            let mut wd = dm.nwmax - 1;
            while wd >= 0 && *om.add(wd as usize) == 0 {
                wd -= 1;
            }
            let maxoff = if wd >= 0 {
                (wd as usize) * 64 + 64 - ((*om.add(wd as usize)).leading_zeros() as usize)
            } else {
                0
            };
            if maxoff == 0 || maxoff > SIFT_MAX_OFFSET {
                return Err(seg_corrupt(
                    seg,
                    c"DOCMAP record has an empty or oversized page.",
                    err,
                ));
            }
            ix.before[p] = ndocs;
            ix.maskidx[p] = k as u8;
            k += 1;
            ix.rows[p] = row;
            ix.rowlen[p] = maxoff as u16;
            ix.xoff[p] = nslots;
            nslots += ((maxoff + 15) & !15) as u32;
            row = row.add(dl_row_bytes(dm.dlcode, maxoff));
            for j in 0..=(wd as usize) {
                ndocs += pc64(*om.add(j));
            }
        }
        if ndocs != dm.current.ndocs {
            return Err(seg_corrupt(
                seg,
                c"DOCMAP record doc count does not match directory entry.",
                err,
            ));
        }
        let used = row.offset_from(dm.rec.cast_const());
        if used < 0 || (used as u64) > dm.reclen || align4(used as u64) != dm.reclen {
            return Err(seg_corrupt(
                seg,
                c"DOCMAP record row bytes do not match record length.",
                err,
            ));
        }
        dm.xslots = nslots;
        dm.xdone.fill(0);
        dm.indexed = true;
    }
    Ok(())
}

pub(crate) unsafe fn load_sb_rs(
    seg: &mut CSiftSegment,
    dm: &mut CDocMap,
    i: i64,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    if dm.cur == i {
        return Ok(());
    }
    // SAFETY: `seg` and `dm` are valid.
    unsafe {
        let r = docref_rs(seg, dm, i as u32, err)?;
        let end_off = if (i + 1) < i64::from(dm.nsb) {
            docref_rs(seg, dm, (i + 1) as u32, err)?.off
        } else {
            dm.recs_end
        };
        let len = end_off - r.off;
        dm.cur = -1;
        dm.indexed = false;
        if dm.om.is_null() {
            dm.om = crate::r3_bm25_ffi::host::host_alloc_aligned_typed::<u64>(
                seg.mcxt,
                SIFT_SB_PAGES * SIFT_OFFMASK_WORDS,
                SIFT_SIMD_ALIGN,
                false,
                err,
            )?;
        }
        if (len as usize) > dm.reccap {
            let cap = (len as usize).max(4096);
            window_grow(seg.mcxt, &mut dm.rec, &mut dm.reccap, cap, 1, 16, err)?;
        }
        seg_read_rs(seg, r.off, len as usize, dm.rec.cast(), err)?;
        ptr::write_bytes(dm.rec.add(len as usize), 0, 16);
        let h = dm.rec.cast::<u32>();
        let h0_raw = *h;
        let h1 = *h.add(1);
        dm.dlcode = (h0_raw >> SIFT_DL_CODE_SHIFT) as c_int;
        let h0 = h0_raw & ((1u32 << SIFT_DL_CODE_SHIFT) - 1);
        *h = h0;
        if h0 != r.ndocs || 8 + u64::from(h1) > len || h1 < 4 {
            let msg = std::ffi::CString::new(format!(
                "DOCMAP record of SB {} has {} docs and a chunk of {} bytes.",
                r.sb, h0, h1
            ))
            .unwrap_or_else(|_| c"DOCMAP record has invalid header or chunk length.".to_owned());
            return Err(r3_seg_corrupt_msg(
                seg.index,
                seg.entry.seg_gen,
                msg.as_ptr(),
                err,
            ));
        }
        if dm.dlcode > 2 {
            return Err(seg_corrupt(
                seg,
                c"DOCMAP record has invalid dl width code.",
                err,
            ));
        }
        let mut count = 0u32;
        let mut bad: *const c_char = ptr::null();
        let mut pm = [0u64; 4];
        let mut got_np = 0;
        let mut width = 0;
        status_ok(r3_seg_chunk_inspect(
            dm.rec.add(8),
            h1,
            &raw mut count,
            &raw mut bad,
            pm.as_mut_ptr(),
            dm.om,
            &raw mut got_np,
            &raw mut width,
            err,
        ))?;
        if count != h0 {
            return Err(seg_corrupt(
                seg,
                c"DOCMAP chunk count does not match doc count.",
                err,
            ));
        }
        if !bad.is_null() {
            return Err(seg_corrupt(seg, c"DOCMAP page chunk is corrupt.", err));
        }
        dm.pagemask.copy_from_slice(&pm[..SIFT_PAGEMASK_WORDS]);
        let mut np = 0i32;
        for w in &dm.pagemask {
            np += pc64(*w) as i32;
        }
        if got_np != np {
            return Err(seg_corrupt(
                seg,
                c"DOCMAP chunk offsets count mismatch.",
                err,
            ));
        }
        dm.np = np;
        dm.nwmax = (width + 7) / 8;
        dm.row0 = dm.rec.add(align4(8 + u64::from(h1)) as usize);
        dm.reclen = len;
        dm.current = r;
        dm.cur = i;
    }
    Ok(())
}

/// Records a delete this handle made in `sb` in the dirty-SB bits it has already read.
pub(crate) unsafe fn note_sb_dirty(seg: &mut CSiftSegment, sb: u32) {
    // SAFETY: `seg.hdr` is valid, `sb` is one of its SBs and `live`, when read, holds a bit per SB.
    unsafe {
        let idx = sb - (*seg.hdr).sb_lo;
        if let Some(dm) = seg.docmap.as_mut() {
            dm.dirty_first = u32::MAX;
        }
        if !seg.live.is_null() {
            *seg.live.cast::<u8>().add((idx / 8) as usize) |= 1 << (idx % 8);
        }
    }
}

pub(super) unsafe fn sb_bit_dirty(
    seg: &mut CSiftSegment,
    sb: u32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if (seg.entry.flags & SIFT_SEG_DIRTY) == 0 {
        return Ok(false);
    }
    // SAFETY: `seg` and `seg.hdr` are valid.
    unsafe {
        let l = seg_live_of(seg);
        let idx = sb - (*seg.hdr).sb_lo;
        let byte = idx / 8;
        if seg.uncached {
            let dm = &mut *docmap_rs(seg, err)?;
            if byte < dm.dirty_first || byte - dm.dirty_first >= SIFT_DIRTY_WINDOW {
                let start = if seg.fmt >= SIFT_SEGFMT_LIVEROWS {
                    live2_dirty_start(&(*live2_rs(seg, err)?).h)
                } else {
                    8
                };
                dm.dirty_first = (byte / SIFT_DIRTY_WINDOW) * SIFT_DIRTY_WINDOW;
                let nbytes = SIFT_DIRTY_WINDOW.min(l.nsb.div_ceil(8) - dm.dirty_first) as usize;
                status_ok(r3_seg_live_copy(
                    &raw const l,
                    start + u64::from(dm.dirty_first),
                    nbytes,
                    dm.dirty.as_mut_ptr(),
                    err,
                ))?;
            }
            return Ok(((dm.dirty[(byte - dm.dirty_first) as usize] >> (idx % 8)) & 1) != 0);
        }
        if seg.live.is_null() {
            let mut p: *mut c_void = ptr::null_mut();
            status_ok(r3_host_alloc(
                seg.mcxt,
                l.nsb.div_ceil(8) as usize,
                false,
                false,
                &raw mut p,
                err,
            ))?;
            seg.live = p;
            let st = if seg.fmt >= SIFT_SEGFMT_LIVEROWS {
                let h = (*live2_rs(seg, err)?).h;
                r3_seg_live2_dirty(&raw const l, &raw const h, seg.live.cast(), err)
            } else {
                r3_seg_live_dirty(&raw const l, seg.live.cast(), err)
            };
            if st != SiftStatus::Ok {
                return Err(st);
            }
        }
        let b = *seg.live.cast::<u8>().add(byte as usize);
        Ok(((b >> (idx % 8)) & 1) != 0)
    }
}
