use crate::common::host_out;
use crate::common::pg_alloc_u8 as pg_alloc;
use crate::common::{corrupt_index_err, invariant_err};
use crate::consts::{SIFT_BLCKSZ, SIFT_MAX_EXTENTS, SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_PAYLOAD};
use crate::store::freelist::{
    BUFFER_LOCK_SHARE, add_space_written, is_space_exclusive, read_chain_rs, set_space_limit, sift_f1c_rel_nblocks_try,
};
pub(crate) use crate::store::shims::{
    sift_f1s_check_interrupts_try, sift_f1s_dir_snap_chain_segs, sift_f1s_new_gen_try, sift_f1s_read_checked_page_try,
    sift_f1s_test_shrink_gate_try, sift_f1s_wt_finish_try, sift_f1s_wt_put_page_try, sift_f1s_wt_release_try,
    sift_f1s_wt_reserve_below_try, sift_f1s_wt_reserve_try,
};
use crate::store::store::rel_name;
use crate::store::types::{CSiftExtent, CSiftFreeExtent, CSiftSegEntry};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f1_store::dir_substrate::wire::{SIFT_FREELIST_CAP, SiftPageType, SiftSegKind};
use sift_host::SiftError;
use sift_pg_base::host_result;
pub(crate) const SPACE_MIN_RUN_BLOCKS: u32 = 16;
use crate::consts::SIFT_TBL_SEG_WBUF;
use crate::store::host::visit_phase;
use crate::tomb::journal::jdir_err;
use sift_abi::bytes::{PageBytes, put_u64_at};
use sift_maint::pjdir::Pjdir;
use sift_maint::relocate::{RelocMap, relocate_lane_header, relocate_lane_link, relocate_segment_header};
use sift_table_f1::wbuf::{WbufHeader, relocate_data_page};
#[derive(Clone, Debug)]
pub(crate) struct ShrinkSeg {
    pub ext: Vec<CSiftExtent>,
    pub ndata: usize,
    pub end: u32,
}
#[derive(Debug)]
pub struct RsShrinkLayout {
    pub(crate) segs: Vec<ShrinkSeg>,
    pub(crate) chain: Vec<u32>,
    pub(crate) free: Vec<CSiftFreeExtent>,
}
#[inline]
fn space_fits(e: &CSiftFreeExtent, min: u32, limit: u32) -> bool {
    e.nblocks >= min && e.start < limit && min <= limit - e.start
}
pub(crate) fn relocation_pick(free: &[CSiftFreeExtent], min: u32, limit: u32) -> Option<usize> {
    let mut best: Option<usize> = None;
    for (k, e) in free.iter().enumerate() {
        if space_fits(e, min, limit) && best.is_none_or(|b| e.start < free[b].start) {
            best = Some(k);
        }
    }
    best
}
pub(crate) fn relocation_leaves_spare(free: &[CSiftFreeExtent], n: usize, given_back: u32) -> bool {
    let spare: u64 = u64::from(given_back) + free.iter().map(|e| u64::from(e.nblocks)).sum::<u64>();
    spare >= n.div_ceil(SIFT_FREELIST_CAP) as u64
}
pub(crate) fn load_free_extents(rel: *mut HostRel) -> Result<Vec<CSiftFreeExtent>, SiftError> {
    crate::store::freelist_ops::with_locked_meta(rel, BUFFER_LOCK_SHARE, |metabuf, _, _| {
        Ok(read_chain_rs(rel, metabuf, 0)?.ext)
    })
}
struct RelocPlan {
    source: Vec<CSiftExtent>,
    fresh: Vec<CSiftExtent>,
    data_at: usize,
    map: RelocMap,
}
fn relocation_plan(
    rel: *mut HostRel,
    entry: &CSiftSegEntry,
    old: &[CSiftExtent],
    blocks: u64,
    limit: u32,
) -> Result<Option<RelocPlan>, SiftError> {
    let immutable = entry.kind == SiftSegKind::Immutable as u8;
    let capacity = if immutable { SIFT_MAX_EXTENTS + 2 } else { blocks as usize };
    let mut free = load_free_extents(rel)?;
    let n = old.len();
    let ndata = if immutable { n - if old[n - 1].start == entry.header_blk { 1 } else { 2 } } else { 0 };
    let mut source = Vec::with_capacity(capacity.min(256));
    let mut fresh = Vec::with_capacity(capacity.min(256));
    let mut data_at = 0usize;
    for phase in 0..2 {
        let first = if phase == 0 { ndata } else { 0 };
        let end = if phase == 0 { n } else { ndata };
        if phase == 1 {
            data_at = source.len();
        }
        for at in first..end {
            let i = if phase == 0 && immutable { n - 1 - (at - first) } else { at };
            let mut rem = old[i];
            let split = phase == 1 || !immutable;
            while rem.nblocks > 0 {
                let min_b = if split { 1 } else { rem.nblocks };
                let Some(best) = relocation_pick(&free, min_b, limit) else {
                    return Ok(None);
                };
                if source.len() == capacity {
                    return Ok(None);
                }
                let take = rem.nblocks.min(free[best].nblocks.min(limit - free[best].start));
                source.push(CSiftExtent { start: rem.start, nblocks: take });
                fresh.push(CSiftExtent { start: free[best].start, nblocks: take });
                free[best].start += take;
                free[best].nblocks -= take;
                rem.start += take;
                rem.nblocks -= take;
            }
        }
    }
    if (immutable && source.len() - data_at > SIFT_MAX_EXTENTS) || !relocation_leaves_spare(&free, n, 0) {
        return Ok(None);
    }
    let map = RelocMap::new(source.clone(), fresh.clone());
    Ok(Some(RelocPlan { source, fresh, data_at, map }))
}
fn relocation_page_type(entry: &CSiftSegEntry, blk: u32, data: bool) -> u16 {
    if blk == entry.header_blk {
        return if entry.kind == SiftSegKind::Immutable as u8 {
            SiftPageType::SegHeader as u16
        } else {
            SiftPageType::WbufHeader as u16
        };
    }
    if entry.kind != SiftSegKind::Immutable as u8 {
        return SiftPageType::WbufData as u16;
    }
    if data { SiftPageType::Data as u16 } else { SiftPageType::Live as u16 }
}
/// Gives the copy of block `blk` its new generation and block references.
#[allow(clippy::too_many_arguments)]
fn relocate_page(
    rel: *mut HostRel,
    entry: &CSiftSegEntry,
    blk: u32,
    ptype: u16,
    generation: u64,
    data: &[CSiftExtent],
    map: &RelocMap,
    page: &mut PageBytes,
) -> Result<(), SiftError> {
    put_u64_at(page, SIFT_BLCKSZ - 8, generation);
    let rows = entry.flags & SIFT_TBL_SEG_WBUF != 0;
    if ptype == SiftPageType::SegHeader as u16 {
        relocate_segment_header(page, generation, data, map)?;
    } else if ptype == SiftPageType::WbufHeader as u16 {
        relocate_lane_header(page, generation, map)?;
        if rows {
            WbufHeader::read(page)?.relocate(page, |b| map.remap(b))?;
        }
    } else if ptype == SiftPageType::WbufData as u16 {
        relocate_lane_link(page, map)?;
        if Pjdir::is_dir(page) {
            let dir = Pjdir::read(page).map_err(|e| jdir_err(rel, blk, e))?;
            visit_phase(8);
            dir.remap(page, |b| map.remap(b))?;
        }
        if rows {
            relocate_data_page(page, generation, |b| map.remap(b))?;
        }
    }
    Ok(())
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_store_relocate(
    rel: *mut HostRel,
    wt: *mut c_void,
    entry_ptr: *const CSiftSegEntry,
    old_ptr: *const CSiftExtent,
    n: i32,
    limit: u32,
    budget: u64,
    entry_new_out: *mut CSiftSegEntry,
    written_out: &mut u64,
) -> Result<(), SiftError> {
    unsafe {
        debug_assert!(is_space_exclusive());
        let (entry, old) = (&*entry_ptr, crate::guard::opt_slice(old_ptr, n.max(0) as usize));
        let blocks: u64 = old.iter().map(|e| u64::from(e.nblocks)).sum();
        if blocks > budget / (SIFT_BLCKSZ as u64) {
            *written_out = 0;
            return Ok(());
        }
        let Some(plan) = relocation_plan(rel, entry, old, blocks, limit)? else {
            *written_out = 0;
            return Ok(());
        };
        let generation = host_out(0u64, |output, err| sift_f1s_new_gen_try(rel, output, err))?;
        set_space_limit(limit);
        let reserve_res: Result<(), SiftError> = (|| {
            for i in 0..plan.source.len() {
                let got_blk = sift_f1s_wt_reserve_try(wt, plan.source[i].nblocks)?;
                if got_blk != plan.fresh[i].start {
                    return Err(invariant_err("sift: relocation allocation differs from its plan"));
                }
            }
            Ok(())
        })();
        set_space_limit(INVALID_BLOCK_NUMBER);
        reserve_res?;
        let mut page = [0u8; SIFT_BLCKSZ];
        let data_ext = &plan.fresh[plan.data_at..];
        for i in 0..plan.source.len() {
            for j in 0..plan.source[i].nblocks {
                let blk = plan.source[i].start + j;
                let ptype = relocation_page_type(entry, blk, i >= plan.data_at);
                sift_f1s_read_checked_page_try(rel, blk, ptype, entry.generation, page.as_mut_ptr())?;
                relocate_page(rel, entry, blk, ptype, generation, data_ext, &plan.map, &mut page)?;
                { sift_f1s_wt_put_page_try(wt, plan.fresh[i].start + j, page.as_ptr()) }?;
                host_result!(sift_f1s_check_interrupts_try())?;
            }
        }
        sift_f1s_wt_finish_try(wt)?;
        let mut fresh_entry = *entry;
        fresh_entry.generation = generation;
        fresh_entry.header_blk = plan.map.remap(entry.header_blk)?;
        add_space_written(blocks);
        *entry_new_out = fresh_entry;
        *written_out = blocks * (SIFT_BLCKSZ as u64);
        Ok(())
    }
}
#[derive(Copy, Clone)]
pub(crate) struct ShiftPart {
    pub src: CSiftExtent,
    pub dst: u32,
    pub ext: i32,
}
#[derive(Copy, Clone)]
pub(crate) struct ShiftPiece {
    pub run: CSiftExtent,
    pub ext: i32,
}
pub(crate) fn load_shift_pieces(
    rel: *mut HostRel,
    entry: &CSiftSegEntry,
    min_end_excl: u32,
    hdrcopy: &mut [u8; SIFT_BLCKSZ],
) -> Result<(u32, Vec<CSiftExtent>, Vec<ShiftPiece>), SiftError> {
    unsafe {
        sift_f1s_read_checked_page_try(
            rel,
            entry.header_blk,
            SiftPageType::SegHeader as u16,
            entry.generation,
            hdrcopy.as_mut_ptr(),
        )
    }?;
    let (info, ext_pairs) = sift_maint::tomb::seghdr_read_info(hdrcopy, SIFT_MAX_EXTENTS);
    let nextents = info.nextents;
    let live_first = info.live_first;
    let live_npages = info.live_npages;
    if nextents as usize > SIFT_MAX_EXTENTS {
        return Err(corrupt_index_err(
            format!("index \"{}\": segment header block {} lists {nextents} extents", rel_name(rel), entry.header_blk),
            "",
        ));
    }
    let ext_vec: Vec<CSiftExtent> =
        ext_pairs.into_iter().map(|(start, nblocks)| CSiftExtent { start, nblocks }).collect();
    let mut pieces = Vec::with_capacity(nextents as usize + 1);
    for (i, &e) in ext_vec.iter().enumerate() {
        if e.start + e.nblocks > min_end_excl {
            pieces.push(ShiftPiece { run: e, ext: i as i32 });
        }
    }
    if live_npages > 0 && live_first + live_npages > min_end_excl {
        pieces.push(ShiftPiece { run: CSiftExtent { start: live_first, nblocks: live_npages }, ext: -1 });
    }
    sift_host::sort::sort_unstable_by(&mut pieces[..], &mut |a, b| {
        let ea = u64::from(a.run.start) + u64::from(a.run.nblocks);
        let eb = u64::from(b.run.start) + u64::from(b.run.nblocks);
        eb.cmp(&ea)
    });
    Ok((nextents, ext_vec, pieces))
}
pub(crate) fn pack_shift_pieces<F>(
    nextents: u32,
    pieces: &[ShiftPiece],
    keep_floor: u32,
    maxblocks: u64,
    mut pick_fn: F,
) -> Result<(Vec<ShiftPart>, usize), SiftError>
where
    F: FnMut(u32, u32, u32) -> Result<Option<(u32, u32)>, SiftError>,
{
    let (mut moved, mut parts, mut ndata) = (0u64, Vec::new(), 0usize);
    for p in pieces {
        if moved >= maxblocks {
            break;
        }
        let mut top = p.run.start + p.run.nblocks;
        let limit = if keep_floor == INVALID_BLOCK_NUMBER { p.run.start } else { keep_floor };
        let mut left =
            if keep_floor == INVALID_BLOCK_NUMBER { p.run.nblocks } else { top - p.run.start.max(keep_floor) };
        if p.ext < 0 {
            if left == p.run.nblocks
                && u64::from(left) <= maxblocks - moved
                && let Some((dst, _)) = pick_fn(left, left, limit)?
            {
                parts.push(ShiftPart { src: CSiftExtent { start: p.run.start, nblocks: left }, dst, ext: -1 });
                moved += u64::from(left);
            }
            continue;
        }
        while left > 0 && moved < maxblocks && (nextents as usize) + ndata < SIFT_MAX_EXTENTS {
            let want = left.min((maxblocks - moved) as u32);
            let min_b = want.min(SPACE_MIN_RUN_BLOCKS);
            let Some((dst, got)) = pick_fn(want, min_b, limit)? else {
                break;
            };
            top -= got;
            parts.push(ShiftPart { src: CSiftExtent { start: top, nblocks: got }, dst, ext: p.ext });
            left -= got;
            moved += u64::from(got);
            ndata += 1;
        }
    }
    Ok((parts, ndata))
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn shift_finish(
    rel: *mut HostRel,
    wt: *mut c_void,
    entry: &CSiftSegEntry,
    orig_extents: &[CSiftExtent],
    hdrcopy: &mut [u8; SIFT_BLCKSZ],
    parts: &mut [ShiftPart],
    newhdr: u32,
    entry_new_out: *mut CSiftSegEntry,
    release_out: *mut *mut CSiftExtent,
    nrelease_out: *mut i32,
) -> Result<u64, SiftError> {
    unsafe {
        let mut copy = [0u8; SIFT_BLCKSZ];
        let mut moved = 0u64;
        for p in parts.iter() {
            let ptype = if p.ext < 0 { SiftPageType::Live as u16 } else { SiftPageType::Data as u16 };
            for j in 0..p.src.nblocks {
                sift_f1s_read_checked_page_try(rel, p.src.start + j, ptype, entry.generation, copy.as_mut_ptr())?;
                { sift_f1s_wt_put_page_try(wt, p.dst + j, copy.as_ptr()) }?;
                host_result!(sift_f1s_check_interrupts_try())?;
            }
            moved += u64::from(p.src.nblocks);
        }
        sift_host::sort::sort_unstable_by_key(&mut parts[..], |p| p.src.start);
        let mut list: Vec<CSiftExtent> = Vec::with_capacity(orig_extents.len() + parts.len());
        let mut by_ext: Vec<Vec<usize>> = vec![Vec::new(); orig_extents.len()];
        let mut set_live = false;
        let mut new_live_first = INVALID_BLOCK_NUMBER;
        for (idx, p) in parts.iter().enumerate() {
            if p.ext >= 0 {
                by_ext[p.ext as usize].push(idx);
            } else {
                set_live = true;
                new_live_first = p.dst;
            }
        }
        for (e_idx, orig) in orig_extents.iter().enumerate() {
            let mut stays = orig.nblocks;
            for &p_idx in &by_ext[e_idx] {
                stays -= parts[p_idx].src.nblocks;
            }
            if stays > 0 {
                list.push(CSiftExtent { start: orig.start, nblocks: stays });
            }
            for &p_idx in &by_ext[e_idx] {
                let dst = parts[p_idx].dst;
                let nb = parts[p_idx].src.nblocks;
                if let Some(last) = list.last_mut()
                    && last.start + last.nblocks == dst
                {
                    last.nblocks += nb;
                } else {
                    list.push(CSiftExtent { start: dst, nblocks: nb });
                }
            }
        }
        let new_pairs: Vec<(u32, u32)> = list.iter().map(|e| (e.start, e.nblocks)).collect();
        sift_maint::tomb::seghdr_rewrite_extents(hdrcopy, &new_pairs, set_live, new_live_first);
        sift_f1s_wt_put_page_try(wt, newhdr, hdrcopy.as_ptr())?;
        sift_f1s_wt_finish_try(wt)?;
        let nrel = parts.len() + 1;
        let rel_ext = pg_alloc(ptr::null_mut(), nrel * size_of::<CSiftExtent>(), false)?.cast::<CSiftExtent>();
        for (i, p) in parts.iter().enumerate() {
            *rel_ext.add(i) = p.src;
        }
        *rel_ext.add(parts.len()) = CSiftExtent { start: entry.header_blk, nblocks: 1 };
        *release_out = rel_ext;
        *nrelease_out = nrel as i32;
        let mut fresh = *entry;
        fresh.header_blk = newhdr;
        *entry_new_out = fresh;
        add_space_written(moved + 1);
        Ok((moved + 1) * (SIFT_BLCKSZ as u64))
    }
}
pub(crate) unsafe fn sift_rs_f1_store_shift(
    rel: *mut HostRel,
    wt: *mut c_void,
    entry_ptr: *const CSiftSegEntry,
    budget: u64,
    entry_new_out: *mut CSiftSegEntry,
    release_out: *mut *mut CSiftExtent,
    nrelease_out: *mut i32,
    written_out: *mut u64,
) -> Result<(), SiftError> {
    unsafe {
        debug_assert!(is_space_exclusive());
        let entry = &*entry_ptr;
        let mut hdrcopy = [0u8; SIFT_BLCKSZ];
        let (nextents, orig_ext, pieces) = load_shift_pieces(rel, entry, 0, &mut hdrcopy)?;
        let mut free = load_free_extents(rel)?;
        let maxblocks = (budget / (SIFT_BLCKSZ as u64)).saturating_sub(1);
        let (mut newhdr, mut hdrfirst) = (INVALID_BLOCK_NUMBER, false);
        if let Some(hb) = relocation_pick(&free, 1, entry.header_blk) {
            newhdr = free[hb].start;
            free[hb].start += 1;
            free[hb].nblocks -= 1;
            hdrfirst = true;
        }
        let (mut parts, _ndata) =
            pack_shift_pieces(nextents, &pieces, INVALID_BLOCK_NUMBER, maxblocks, |want, min_b, limit| {
                let Some(best) = relocation_pick(&free, min_b, limit) else {
                    return Ok(None);
                };
                let got = want.min(free[best].nblocks.min(limit - free[best].start));
                let dst = free[best].start;
                free[best].start += got;
                free[best].nblocks -= got;
                Ok(Some((dst, got)))
            })?;
        let mut rel_nblks = 0u32;
        if !hdrfirst {
            rel_nblks = sift_f1c_rel_nblocks_try(rel)?;
            if !parts.is_empty()
                && let Some(hb) = relocation_pick(&free, 1, rel_nblks)
            {
                newhdr = free[hb].start;
            }
        }
        let (mut given_back, parts_plus_one) = (0u32, parts.len() + 1);
        if let Some(last) = parts.last_mut()
            && last.ext >= 0
            && last.src.nblocks > SPACE_MIN_RUN_BLOCKS
            && !relocation_leaves_spare(&free, parts_plus_one, 0)
        {
            last.src.start += 1;
            last.src.nblocks -= 1;
            given_back = 1;
        }
        if (!hdrfirst && newhdr == INVALID_BLOCK_NUMBER) || !relocation_leaves_spare(&free, parts.len() + 1, given_back)
        {
            *written_out = 0;
            return Ok(());
        }
        let res: Result<(), SiftError> = (|| {
            if hdrfirst {
                set_space_limit(entry.header_blk);
                if sift_f1s_wt_reserve_try(wt, 1)? != newhdr {
                    return Err(invariant_err("sift: shift allocation differs from its plan"));
                }
            }
            for p in &parts {
                set_space_limit(if p.ext < 0 { p.src.start } else { orig_ext[p.ext as usize].start });
                if sift_f1s_wt_reserve_try(wt, p.src.nblocks)? != p.dst {
                    return Err(invariant_err("sift: shift allocation differs from its plan"));
                }
            }
            if !hdrfirst {
                set_space_limit(rel_nblks);
                if sift_f1s_wt_reserve_try(wt, 1)? != newhdr {
                    return Err(invariant_err("sift: shift allocation differs from its plan"));
                }
            }
            Ok(())
        })();
        set_space_limit(INVALID_BLOCK_NUMBER);
        res?;
        let bytes = shift_finish(
            rel,
            wt,
            entry,
            &orig_ext,
            &mut hdrcopy,
            &mut parts,
            newhdr,
            entry_new_out,
            release_out,
            nrelease_out,
        )?;
        *written_out = bytes;
        Ok(())
    }
}
const _: usize = SIFT_PAGE_DATA_OFFSET + SIFT_PAGE_PAYLOAD;
