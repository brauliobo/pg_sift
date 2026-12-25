//! Bounded SB doc-length and liveness cache (`DocCache`, `SBDocs`).

use crate::r3_bm25_ffi::status::status_ok;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::align::align8;
use sift_abi::format::SIFT_OFFMASK_WORDS;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25_simd::SiftGrp;

use crate::r3_bm25_ffi::host::r3_host_alloc;
use crate::r3_bm25_ffi::liveness::seg_live_rows_rs;
use crate::r3_bm25_ffi::seg_abi::{
    CDocCache, CDocMap, CDocSet, CSBDocSlots, CSBDocs, CSiftDocChunk, CSiftSegment,
    SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES, SIFT_SEG_DIRTY, dl_code_bits, dl_row_bytes,
    r3_seg_note_stream_docs, sift_key_block,
};
use crate::r3_bm25_ffi::segment::{indexed_rs, seg_corrupt, seg_docs_rs, sift_seg_release_sb};

use super::{DOCSET_MAX_RESERVE, doccache_release};

#[inline]
fn sbdocs_start(e: &CSBDocs, page: usize) -> u32 {
    e.slots.base[page / 64] + u32::from(e.slots.start[page])
}

unsafe fn sbdocs_layout(dm: &CDocMap, bits: usize, slots: &mut CSBDocSlots) -> u32 {
    let mut start = 0u32;
    let shift = bits.trailing_zeros();
    // SAFETY: `dm.ix` is valid.
    let ix = unsafe { &*dm.ix };
    for p in 0..SIFT_SB_PAGES {
        if p % 64 == 0 {
            slots.base[p / 64] = start;
        }
        slots.start[p] = (start - slots.base[p / 64]) as u16;
        if !ix.rows[p].is_null() {
            start += ((dl_row_bytes(dm.dlcode, ix.rowlen[p] as usize) * 8) >> shift) as u32;
        }
    }
    slots.base[SIFT_PAGEMASK_WORDS] = start;
    slots.start[SIFT_SB_PAGES] = 0;
    start
}

#[inline]
unsafe fn sbdocs_slot_dl(e: &CSBDocs, slot: usize) -> u16 {
    // SAFETY: `e.dl` holds `total * bits / 8` bytes.
    unsafe {
        match e.bits {
            4 => u16::from((*e.dl.add(slot / 2) >> ((slot % 2) * 4)) & 15),
            8 => u16::from(*e.dl.add(slot)),
            _ => ptr::read_unaligned(e.dl.cast::<u16>().add(slot)),
        }
    }
}

unsafe fn bits_or(mut dst: *mut u8, pos: u32, mut m: u64) {
    let sh = pos % 8;
    // SAFETY: `dst` covers `[pos/8 .. (pos+64)/8]`.
    unsafe {
        dst = dst.add((pos / 8) as usize);
        *dst |= (m << sh) as u8;
        dst = dst.add(1);
        m = if sh != 0 { m >> (8 - sh) } else { m >> 8 };
        while m != 0 {
            *dst |= m as u8;
            dst = dst.add(1);
            m >>= 8;
        }
    }
}

unsafe fn sbdocs_mark_dead(
    seg: &mut CSiftSegment,
    dm: &CDocMap,
    sb: u32,
    e: &mut CSBDocs,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `seg`, `dm`, and `e` are valid.
    unsafe {
        let mut legacy = core::mem::zeroed::<SiftGrp>();
        let g = seg_live_rows_rs(seg, sb, &raw mut legacy, err)?;
        let mut row = if g.is_null() { ptr::null() } else { (*g).off };
        let gw = if g.is_null() { 0 } else { (*g).w as usize };
        let ix = &*dm.ix;
        let mut any = 0u64;
        for p in 0..SIFT_SB_PAGES {
            let present = dm.om.add(usize::from(ix.maskidx[p]) * SIFT_OFFMASK_WORDS);
            let mut live = [0u64; SIFT_OFFMASK_WORDS];
            if !g.is_null() && (((*g).pages[p / 64] >> (p % 64)) & 1) != 0 {
                ptr::copy_nonoverlapping(row, live.as_mut_ptr().cast(), gw);
                row = row.add(gw);
            }
            if ix.rows[p].is_null() {
                continue;
            }
            for (wd, &lw) in live.iter().enumerate().take(SIFT_OFFMASK_WORDS) {
                let m = *present.add(wd) & !lw;
                if m != 0 {
                    bits_or(e.dead, sbdocs_start(e, p) + (wd as u32) * 64, m);
                }
                any |= m;
            }
        }
        Ok(any != 0)
    }
}

unsafe fn sbdocs_room(
    dc: &mut CDocCache,
    size: usize,
    err: *mut SiftErrBuf,
) -> Result<*mut CSBDocs, SiftStatus> {
    // SAFETY: `dc.set` is valid.
    unsafe {
        let set = &mut *dc.set;
        if set.used.saturating_add(align8(size)) > set.budget {
            doccache_release(dc);
            let mut p: *mut c_void = ptr::null_mut();
            status_ok(r3_host_alloc(dc.mcxt, size, false, false, &raw mut p, err))?;
            dc.spare = p.cast();
            return Ok(dc.spare);
        }
        let e: *mut CSBDocs = if !set.share.is_null() {
            set.share.add(set.used).cast()
        } else {
            let mut p: *mut c_void = ptr::null_mut();
            status_ok(r3_host_alloc(
                set.entries,
                size,
                false,
                false,
                &raw mut p,
                err,
            ))?;
            p.cast()
        };
        set.used += align8(size);
        Ok(e)
    }
}

unsafe fn sbdocs_build(
    dc: &mut CDocCache,
    sb: u32,
    err: *mut SiftErrBuf,
) -> Result<*mut CSBDocs, SiftStatus> {
    // SAFETY: `dc.seg` is valid.
    unsafe {
        let seg = &mut *dc.seg;
        let mut ch = core::mem::zeroed::<CSiftDocChunk>();
        if !seg_docs_rs(seg, sb, &mut ch, err)? {
            return Err(seg_corrupt(
                seg,
                c"A posting lies in a superblock without docs.",
                err,
            ));
        }
        r3_seg_note_stream_docs(ch.ndocs);
        ch.dirty = (seg.entry.flags & SIFT_SEG_DIRTY) != 0;
        let dm = &*indexed_rs(seg, &ch, err)?;
        let bits = dl_code_bits(dm.dlcode);
        let mut slots = core::mem::zeroed::<CSBDocSlots>();
        let total = sbdocs_layout(dm, bits, &mut slots);
        let dllen = ((total as usize) * bits) / 8;
        let deadlen = if ch.dirty {
            (total as usize).div_ceil(8)
        } else {
            0
        };
        let e_ptr = sbdocs_room(dc, size_of::<CSBDocs>() + dllen + deadlen, err)?;
        let e = &mut *e_ptr;
        e.dc = dc;
        e.collision = ptr::null_mut();
        e.slots = slots;
        e.bits = bits as u8;
        e.dl = e_ptr.add(1).cast();
        e.dead = e.dl.add(dllen);
        ptr::copy_nonoverlapping(dm.row0, e.dl, dllen);
        ptr::write_bytes(e.dead, 0, deadlen);
        if !ch.dirty || !sbdocs_mark_dead(seg, dm, sb, e, err)? {
            e.dead = ptr::null_mut();
        }
        e.sb = sb;
        Ok(e_ptr)
    }
}

pub(super) unsafe fn sbdocs_get_rs(
    dc: &mut CDocCache,
    sb: u32,
    err: *mut SiftErrBuf,
) -> Result<*mut CSBDocs, SiftStatus> {
    // SAFETY: `dc.set` and `dc.seg` are valid.
    unsafe {
        let set = &*dc.set;
        let seg_gen = (*dc.seg).entry.seg_gen;
        let bidx = ((u64::from(sb)
            .wrapping_mul(0x9e37_79b1)
            .wrapping_add(seg_gen))
            % (set.nbuckets as u64)) as usize;
        let bucket = set.buckets.add(bidx);
        let mut e = *bucket;
        while !e.is_null() {
            if ptr::eq((*e).dc, dc) && (*e).sb == sb {
                return Ok(e);
            }
            e = (*e).collision;
        }
        if !dc.spare.is_null() && (*dc.spare).sb == sb {
            return Ok(dc.spare);
        }
        let built = sbdocs_build(dc, sb, err)?;
        if built != dc.spare {
            (*built).collision = *bucket;
            *bucket = built;
        }
        if dc.set != (&raw mut dc.own) {
            sift_seg_release_sb(dc.seg);
        }
        Ok(built)
    }
}

pub(super) unsafe fn sbdocs_raw_rs(
    dc: &CDocCache,
    e: &CSBDocs,
    key: u64,
    slot_out: &mut u32,
    err: *mut SiftErrBuf,
) -> Result<u16, SiftStatus> {
    let page = (sift_key_block(key) as usize) & (SIFT_SB_PAGES - 1);
    let off = (key & 0xFFFF) as i32 - 1;
    let mut dl = 0u16;
    if off >= 0 && (off as u32) < sbdocs_start(e, page + 1) - sbdocs_start(e, page) {
        let sl = sbdocs_start(e, page) + (off as u32);
        *slot_out = sl;
        // SAFETY: `sl` is within `e.dl`.
        dl = unsafe { sbdocs_slot_dl(e, sl as usize) };
    }
    if dl == 0 {
        // SAFETY: `dc.seg` is valid.
        return Err(unsafe { seg_corrupt(&*dc.seg, c"Posting is not a doc of the segment.", err) });
    }
    Ok(dl)
}

pub(super) unsafe fn sbdocs_dl_rs(
    dc: &CDocCache,
    e: &CSBDocs,
    key: u64,
    err: *mut SiftErrBuf,
) -> Result<u16, SiftStatus> {
    let mut slot = 0u32;
    // SAFETY: forwarded to `sbdocs_raw_rs`.
    let dl = unsafe { sbdocs_raw_rs(dc, e, key, &mut slot, err)? };
    if !e.dead.is_null() {
        // SAFETY: `slot / 8` is within `e.dead`.
        let dead = unsafe { ((*e.dead.add((slot / 8) as usize) >> (slot % 8)) & 1) != 0 };
        if dead {
            return Ok(0);
        }
    }
    Ok(dl)
}

pub(super) unsafe fn docset_init_rs(
    set: &mut CDocSet,
    mcxt: *mut c_void,
    budget: usize,
    reserve: bool,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let n = (budget / size_of::<CSBDocs>()).clamp(1, 4096);
    let use_share = reserve && budget <= DOCSET_MAX_RESERVE;
    let used = align8(n * size_of::<*mut CSBDocs>());
    set.budget = budget;
    set.entries = mcxt;
    set.nbuckets = n;
    set.used = used;
    // SAFETY: allocates in `mcxt`.
    unsafe {
        if use_share {
            let mut p: *mut c_void = ptr::null_mut();
            status_ok(r3_host_alloc(
                mcxt,
                budget.max(used),
                false,
                false,
                &raw mut p,
                err,
            ))?;
            set.share = p.cast();
            set.buckets = p.cast();
        } else {
            set.share = ptr::null_mut();
            set.buckets = crate::r3_bm25_ffi::host::host_alloc_typed::<*mut CSBDocs>(
                mcxt, n, false, false, err,
            )?;
        }
        ptr::write_bytes(set.buckets, 0, n);
    }
    Ok(())
}

pub(super) unsafe fn doccache_init_rs(
    dc: &mut CDocCache,
    seg: *mut CSiftSegment,
    mcxt: *mut c_void,
    budget: usize,
    shared: *mut CDocSet,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: zeroes and initializes `dc`.
    unsafe {
        ptr::write_bytes(dc, 0, 1);
        dc.seg = seg;
        dc.mcxt = if !shared.is_null() {
            (*shared).entries
        } else {
            mcxt
        };
        dc.set = if !shared.is_null() {
            shared
        } else {
            &raw mut dc.own
        };
        if shared.is_null() && budget > 0 {
            docset_init_rs(&mut dc.own, mcxt, budget, false, err)?;
        }
    }
    Ok(())
}

/* ---- Fallible C-ABI entrypoints ---- */

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_doccache_init(
    dc: *mut CDocCache,
    seg: *mut CSiftSegment,
    mcxt: *mut c_void,
    budget: usize,
    shared: *mut CDocSet,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarded to `doccache_init_rs`.
    unsafe {
        doccache_init_rs(&mut *dc, seg, mcxt, budget, shared, err)
            .err()
            .unwrap_or(SiftStatus::Ok)
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_sbdocs_get(
    dc: *mut CDocCache,
    sb: u32,
    out: *mut *mut CSBDocs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarded to `sbdocs_get_rs`.
    unsafe {
        match sbdocs_get_rs(&mut *dc, sb, err) {
            Ok(e) => {
                *out = e;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_sbdocs_raw(
    dc: *mut CDocCache,
    e: *const CSBDocs,
    key: u64,
    slot: *mut u32,
    out_dl: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarded to `sbdocs_raw_rs`.
    unsafe {
        let mut sl = 0u32;
        match sbdocs_raw_rs(&*dc, &*e, key, &mut sl, err) {
            Ok(dl) => {
                *slot = sl;
                *out_dl = dl;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
