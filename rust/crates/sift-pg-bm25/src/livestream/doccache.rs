use super::{DOCSET_MAX_RESERVE, doccache_release};
use crate::host::{alloc_typed, pg_alloc_res, res_out_to_status, res_to_status};
use crate::liveness::seg_live_rows_rs;
use crate::seg_abi::{
    CDocCache, CDocMap, CDocSet, CSBDocSlots, CSBDocs, CSiftDocChunk, CSiftSegment,
    SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES, SIFT_SEG_DIRTY, dl_code_bits, dl_row_bytes,
    seg_note_stream_docs, sift_key_block,
};
use crate::segment::{indexed_rs, seg_corrupt_err, seg_docs_rs, sift_seg_release_sb};
use core::mem::size_of;
use core::ptr;
use sift_abi::align::align8;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::bm25::simd::SiftGrp;
#[inline]
fn sbdocs_start(e: &CSBDocs, page: usize) -> u32 {
    e.slots.base[page / 64] + u32::from(e.slots.start[page])
}
fn sbdocs_layout(dm: &CDocMap, bits: usize, slots: &mut CSBDocSlots) -> u32 {
    let mut start = 0u32;
    let shift = bits.trailing_zeros();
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
fn sbdocs_slot_dl(e: &CSBDocs, slot: usize) -> u16 {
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
) -> Result<bool, SiftError> {
    unsafe {
        let mut legacy = <SiftGrp as FromZeros>::new_zeroed();
        let g_ptr = seg_live_rows_rs(seg, sb, &raw mut legacy)?;
        let g_ref = (!g_ptr.is_null()).then(|| &*g_ptr);
        let mut row = g_ref.map_or(ptr::null(), |g| g.off);
        let gw = g_ref.map_or(0, |g| g.w as usize);
        let (ix, mut any) = (&*dm.ix, 0u64);
        for p in 0..SIFT_SB_PAGES {
            let present = opt_slice(
                dm.om.add(usize::from(ix.maskidx[p]) * SIFT_OFFMASK_WORDS),
                SIFT_OFFMASK_WORDS,
            );
            let mut live = [0u64; SIFT_OFFMASK_WORDS];
            if let Some(g) = g_ref
                && ((g.pages[p / 64] >> (p % 64)) & 1) != 0
            {
                sift_pg_base::guard::copy_opt(row, live.as_mut_ptr().cast(), gw);
                row = row.add(gw);
            }
            if ix.rows[p].is_null() {
                continue;
            }
            for (wd, (&pw, &lw)) in present.iter().zip(live.iter()).enumerate() {
                let m = pw & !lw;
                if m != 0 {
                    bits_or(e.dead, sbdocs_start(e, p) + (wd as u32) * 64, m);
                }
                any |= m;
            }
        }
        Ok(any != 0)
    }
}
unsafe fn sbdocs_room(dc: &mut CDocCache, size: usize) -> Result<*mut CSBDocs, SiftError> {
    unsafe {
        let set = &mut *dc.set;
        if set.used.saturating_add(align8(size)) > set.budget {
            doccache_release(dc);
            dc.spare = pg_alloc_res(dc.mcxt, size, false, false)?;
            return Ok(dc.spare);
        }
        let e: *mut CSBDocs = if !set.share.is_null() {
            set.share.add(set.used).cast()
        } else {
            pg_alloc_res(set.entries, size, false, false)?
        };
        set.used += align8(size);
        Ok(e)
    }
}
unsafe fn sbdocs_build(dc: &mut CDocCache, sb: u32) -> Result<*mut CSBDocs, SiftError> {
    unsafe {
        let seg = &mut *dc.seg;
        let mut ch = <CSiftDocChunk as FromZeros>::new_zeroed();
        if !seg_docs_rs(seg, sb, &mut ch)? {
            return Err(seg_corrupt_err(
                seg,
                c"A posting lies in a superblock without docs.",
            ));
        }
        seg_note_stream_docs(ch.ndocs);
        ch.dirty = (seg.entry.flags & SIFT_SEG_DIRTY) != 0;
        let dm = &*indexed_rs(seg, &ch)?;
        let bits = dl_code_bits(dm.dlcode);
        let mut slots = <CSBDocSlots as FromZeros>::new_zeroed();
        let total = sbdocs_layout(dm, bits, &mut slots);
        let dllen = ((total as usize) * bits) / 8;
        let deadlen = if ch.dirty {
            (total as usize).div_ceil(8)
        } else {
            0
        };
        let e_ptr = sbdocs_room(dc, size_of::<CSBDocs>() + dllen + deadlen)?;
        let e = &mut *e_ptr;
        e.dc = dc;
        e.collision = ptr::null_mut();
        e.slots = slots;
        e.bits = bits as u8;
        e.dl = e_ptr.add(1).cast();
        e.dead = e.dl.add(dllen);
        sift_pg_base::guard::copy_opt(dm.row0, e.dl, dllen);
        sift_pg_base::guard::opt_slice_mut(e.dead, deadlen).fill(0);
        if !ch.dirty || !sbdocs_mark_dead(seg, dm, sb, e)? {
            e.dead = ptr::null_mut();
        }
        e.sb = sb;
        Ok(e_ptr)
    }
}
pub(super) unsafe fn sbdocs_get_rs(dc: &mut CDocCache, sb: u32) -> Result<*mut CSBDocs, SiftError> {
    unsafe {
        let (set_ptr, seg_gen) = (dc.set, (&*dc.seg).entry.seg_gen);
        let nbuckets = (&*set_ptr).nbuckets;
        let bidx = ((u64::from(sb)
            .wrapping_mul(0x9e37_79b1)
            .wrapping_add(seg_gen))
            % (nbuckets as u64)) as usize;
        let bucket = &mut opt_slice_mut((&*set_ptr).buckets, nbuckets)[bidx];
        let mut e = *bucket;
        while !e.is_null() {
            let er = &*e;
            if ptr::eq(er.dc, dc) && er.sb == sb {
                return Ok(e);
            }
            e = er.collision;
        }
        if !dc.spare.is_null() && (&*dc.spare).sb == sb {
            return Ok(dc.spare);
        }
        let built = sbdocs_build(dc, sb)?;
        if built != dc.spare {
            let bucket = &mut opt_slice_mut((&*dc.set).buckets, nbuckets)[bidx];
            (&mut *built).collision = *bucket;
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
) -> Result<u16, SiftError> {
    let page = (sift_key_block(key) as usize) & (SIFT_SB_PAGES - 1);
    let off = (key & 0xFFFF) as i32 - 1;
    let mut dl = 0u16;
    if off >= 0 && (off as u32) < sbdocs_start(e, page + 1) - sbdocs_start(e, page) {
        let sl = sbdocs_start(e, page) + (off as u32);
        *slot_out = sl;
        dl = sbdocs_slot_dl(e, sl as usize);
    }
    if dl == 0 {
        return Err(unsafe { seg_corrupt_err(&*dc.seg, c"Posting is not a doc of the segment.") });
    }
    Ok(dl)
}
pub(super) unsafe fn sbdocs_dl_rs(dc: &CDocCache, e: &CSBDocs, key: u64) -> Result<u16, SiftError> {
    unsafe {
        let mut slot = 0u32;
        let dl = sbdocs_raw_rs(dc, e, key, &mut slot)?;
        if !e.dead.is_null() {
            let idx = (slot / 8) as usize;
            let dead = ((opt_slice(e.dead, idx + 1)[idx] >> (slot % 8)) & 1) != 0;
            if dead {
                return Ok(0);
            }
        }
        Ok(dl)
    }
}
pub(super) unsafe fn docset_init_rs(
    set: &mut CDocSet,
    mcxt: *mut sift_abi::HostMemCtx,
    budget: usize,
    reserve: bool,
) -> Result<(), SiftError> {
    let n = (budget / size_of::<CSBDocs>()).clamp(1, 4096);
    let use_share = reserve && budget <= DOCSET_MAX_RESERVE;
    let used = align8(n * size_of::<*mut CSBDocs>());
    set.budget = budget;
    set.entries = mcxt;
    set.nbuckets = n;
    set.used = used;
    unsafe {
        if use_share {
            let p = pg_alloc_res::<u8>(mcxt, budget.max(used), false, false)?;
            set.share = p;
            set.buckets = p.cast();
        } else {
            set.share = ptr::null_mut();
            set.buckets = alloc_typed::<*mut CSBDocs>(mcxt, n, false, false)?;
        }
        sift_pg_base::guard::opt_slice_mut(
            set.buckets.cast::<u8>(),
            n * core::mem::size_of::<*mut CSBDocs>(),
        )
        .fill(0);
    }
    Ok(())
}
pub(super) unsafe fn doccache_init_rs(
    dc: &mut CDocCache,
    seg: *mut CSiftSegment,
    mcxt: *mut sift_abi::HostMemCtx,
    budget: usize,
    shared: *mut CDocSet,
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::guard::opt_slice_mut(
            (dc as *mut CDocCache).cast::<u8>(),
            core::mem::size_of::<CDocCache>(),
        )
        .fill(0);
        dc.seg = seg;
        dc.mcxt = if !shared.is_null() {
            (&*shared).entries
        } else {
            mcxt
        };
        dc.set = if !shared.is_null() {
            shared
        } else {
            &raw mut dc.own
        };
        if shared.is_null() && budget > 0 {
            docset_init_rs(&mut dc.own, mcxt, budget, false)?;
        }
    }
    Ok(())
}
/* ---- Fallible C-ABI entrypoints ---- */
pub unsafe fn sift_rs_r3_doccache_init(
    dc: &mut CDocCache,
    seg: *mut CSiftSegment,
    mcxt: *mut sift_abi::HostMemCtx,
    budget: usize,
    shared: *mut CDocSet,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { res_to_status(doccache_init_rs(dc, seg, mcxt, budget, shared), err) }
}
pub unsafe fn sift_rs_r3_sbdocs_get(
    dc: &mut CDocCache,
    sb: u32,
    out: &mut *mut CSBDocs,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { res_out_to_status(sbdocs_get_rs(dc, sb), out, err) }
}
pub unsafe fn sift_rs_r3_sbdocs_raw(
    dc: &CDocCache,
    e: &CSBDocs,
    key: u64,
    slot: &mut u32,
    out_dl: &mut u16,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut sl = 0u32;
        let res = sbdocs_raw_rs(dc, e, key, &mut sl);
        if res.is_ok() {
            *slot = sl;
        }
        res_out_to_status(res, out_dl, err)
    }
}
