use crate::bm25::bm25::LaneCheck;
use crate::common::{corrupt_index_err, pg_alloc_u8 as pg_alloc, pg_free};
use crate::consts::{SIFT_BLCKSZ, SIFT_LANES, SIFT_PAGE_DATA_OFFSET};
use crate::store::shims::sift_f1lt_set_page_used;
use crate::store::store::rel_name;
use crate::store::types::{CSiftExtent, CSiftSegEntry};
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::bytes::u32_at;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f1_store::dir_substrate::wire::SiftSegKind;
use sift_host::SiftError;
const EDIT_HEAD_FRAGS: usize = 6;
const EDIT_APPEND_FRAGS: usize = 4;
const EDIT_GAP: usize = 4;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftLaneData {
    pub head: u32,
    pub tail: u32,
    pub npages: u32,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWbufHeaderData {
    pub generation: u64,
    pub lanes: [CSiftLaneData; SIFT_LANES],
}
sift_pg_base::from_zeros!(CSiftWbufHeaderData);
const _: () = assert!(size_of::<CSiftWbufHeaderData>() == 104);
pub unsafe extern "C" fn sift_lane_init_page(page: *mut u8, hdrsize: usize) {
    unsafe {
        let data = page.add(SIFT_PAGE_DATA_OFFSET);
        sift_pg_base::zero::zero_slice(data, hdrsize);
        ptr::write_unaligned(data.cast::<u32>(), INVALID_BLOCK_NUMBER);
        sift_f1lt_set_page_used(page, hdrsize as u32);
    }
}
pub unsafe fn sift_lane_init_header(page: *mut u8, generation: u64, first: u32, nlanes: i32) {
    let mut hdr = CSiftWbufHeaderData {
        generation,
        lanes: [CSiftLaneData { head: INVALID_BLOCK_NUMBER, tail: INVALID_BLOCK_NUMBER, npages: 0 }; SIFT_LANES],
    };
    let nl = (nlanes.max(0) as usize).min(SIFT_LANES);
    for (l, slot) in hdr.lanes.iter_mut().enumerate().take(nl) {
        let blk = first + l as u32;
        *slot = CSiftLaneData { head: blk, tail: blk, npages: 1 };
    }
    unsafe {
        ptr::write_unaligned(page.add(SIFT_PAGE_DATA_OFFSET).cast::<CSiftWbufHeaderData>(), hdr);
        sift_f1lt_set_page_used(page, size_of::<CSiftWbufHeaderData>() as u32);
    }
}
pub unsafe extern "C" fn sift_lane_npages(hdr: *const CSiftWbufHeaderData) -> u32 {
    let h = unsafe { &*hdr };
    h.lanes.iter().map(|l| l.npages).sum()
}
pub unsafe fn sift_lane_swap_active(dir: *mut u8, sealed: u64, fresh: *const CSiftSegEntry) {
    unsafe {
        let nsegs_p = dir.add(4).cast::<u16>();
        let nsegs = usize::from(ptr::read_unaligned(nsegs_p));
        let segs = dir.add(8).cast::<CSiftSegEntry>();
        for i in 0..nsegs {
            let s = &mut *segs.add(i);
            if s.generation == sealed {
                s.kind = SiftSegKind::WbufSealed as u8;
            }
        }
        *segs.add(nsegs) = *fresh;
        *nsegs_p = (nsegs + 1) as u16;
    }
}
pub unsafe extern "C" fn sift_rs_f1_edit_regions(
    page: *const u8,
    before: *const u8,
    headlen: usize,
    old_lower: u16,
    new_lower: u16,
    extra_off: usize,
    extra_len: usize,
    extra: *const u8,
    frag_out: *mut [u16; 2],
) -> i32 {
    unsafe {
        let (pg, bef) = (crate::guard::opt_slice(page, SIFT_BLCKSZ), crate::guard::opt_slice(before, headlen));
        fn delta(after: &[u8], before_opt: Option<&[u8]>, off: usize, cap: usize, out: &mut [[u16; 2]]) -> usize {
            let changed = |i: usize| -> bool {
                let b = before_opt.map_or(0, |s| s[i]);
                after[i] != b
            };
            let mut len = after.len();
            while len > 0 && !changed(len - 1) {
                len -= 1;
            }
            let (mut nf, mut i) = (0usize, 0usize);
            loop {
                if i >= len {
                    break;
                }
                if !changed(i) {
                    i += 1;
                    continue;
                }
                let mut end = i + 1;
                if nf == cap - 1 {
                    end = len;
                } else {
                    for j in end..len {
                        if j - end > EDIT_GAP {
                            break;
                        }
                        if changed(j) {
                            end = j + 1;
                        }
                    }
                }
                out[nf] = [(off + i) as u16, (end - i) as u16];
                nf += 1;
                i = end;
            }
            nf
        }
        let frags = crate::guard::opt_slice_mut(frag_out, EDIT_HEAD_FRAGS + 1 + EDIT_APPEND_FRAGS);
        let mut n = delta(&pg[..headlen], Some(bef), 0, EDIT_HEAD_FRAGS, frags);
        if extra_len > 0 {
            if extra_off + extra_len <= usize::from(old_lower) {
                let ex = crate::guard::opt_slice(extra, extra_len);
                n += delta(&pg[extra_off..extra_off + extra_len], Some(ex), extra_off, 1, &mut frags[n..]);
            } else {
                frags[n] = [extra_off as u16, extra_len as u16];
                n += 1;
            }
        }
        if new_lower > old_lower {
            let (lo, hi) = (usize::from(old_lower), usize::from(new_lower));
            n += delta(&pg[lo..hi], None, lo, EDIT_APPEND_FRAGS, &mut frags[n..]);
        }
        n as i32
    }
}
pub(crate) unsafe fn sift_rs_f1_blocks_to_extents(
    blks: *mut u32,
    nb: i32,
    header: u32,
    n_out: *mut i32,
    ext_out: *mut *mut CSiftExtent,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut v: Vec<u32> = Vec::with_capacity((nb.max(0) as usize) + 1);
        if nb > 0 && !blks.is_null() {
            v.extend_from_slice(crate::guard::opt_slice(blks, nb.max(0) as usize));
        }
        v.push(header);
        pg_free(blks);
        v.sort_unstable();
        let mut exts: Vec<CSiftExtent> = Vec::with_capacity(v.len());
        for blk in v {
            if let Some(last) = exts.last_mut()
                && last.start + last.nblocks == blk
            {
                last.nblocks += 1;
            } else {
                exts.push(CSiftExtent { start: blk, nblocks: 1 });
            }
        }
        let out_p =
            pg_alloc(ptr::null_mut(), exts.len().max(1) * size_of::<CSiftExtent>(), false)?.cast::<CSiftExtent>();
        sift_pg_base::guard::write_slice(out_p, exts.as_ref());
        *n_out = exts.len() as i32;
        *ext_out = out_p;
        Ok(())
    }
}
fn lane_step(index: *mut HostRel, generation: u64, steps: &mut u32) -> Result<(), SiftError> {
    crate::store::host::try_check_interrupts()?;
    *steps += 1;
    if *steps > 1024 && *steps > crate::store::host::try_rel_nblocks(index)? {
        return Err(corrupt_index_err(
            format!("sift index \"{}\" is corrupted", rel_name(index)),
            format!("A lane of write buffer {generation} is a cycle."),
        ));
    }
    Ok(())
}
/// The pages of the write buffer `entry`, lane after lane.
///
/// # Safety
/// `index` is an open relation.
pub(crate) unsafe fn lane_block_list(index: *mut HostRel, entry: &CSiftSegEntry) -> Result<Vec<u32>, SiftError> {
    let hdr = crate::lane::ops::lane_read_header_rs(index, entry)?;
    let mut blks: Vec<u32> = Vec::with_capacity(64);
    let mut steps = 0u32;
    for lane in &hdr.lanes {
        let mut blk = lane.head;
        while blk != INVALID_BLOCK_NUMBER {
            lane_step(index, entry.generation, &mut steps)?;
            blks.push(blk);
            blk = crate::lane::ops::f1lt_read_next_blk_rs(index, blk, entry.generation)?;
        }
    }
    Ok(blks)
}
pub(crate) unsafe fn try_lane_blocks(
    index: *mut HostRel,
    entry: *const CSiftSegEntry,
) -> Result<(i32, *mut u32), SiftError> {
    unsafe {
        let blks = lane_block_list(index, &*entry)?;
        let out_p = pg_alloc(ptr::null_mut(), blks.len().max(1) * size_of::<u32>(), false)?.cast::<u32>();
        sift_pg_base::guard::write_slice(out_p, blks.as_ref());
        Ok((blks.len() as i32, out_p))
    }
}
pub(crate) unsafe fn sift_rs_f1_lane_blocks(
    index: *mut HostRel,
    entry: *const CSiftSegEntry,
    n_out: *mut i32,
    blks_out: *mut *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let (n, blks) = try_lane_blocks(index, entry)?;
            *n_out = n;
            *blks_out = blks;
            Ok(())
        })
    }
}
/// Checks the chains of the write buffer `e` and passes each page, with its block, to `check`.
///
/// # Safety
/// `index` is an open relation.
pub unsafe fn sift_lane_verify(
    index: *mut HostRel,
    e: &CSiftSegEntry,
    hdrsize: usize,
    check: LaneCheck<'_>,
) -> Result<(), SiftError> {
    let hdr = crate::lane::ops::lane_read_header_rs(index, e)?;
    if hdr.generation != e.generation {
        return Err(corrupt_index_err(
            format!("sift index \"{}\" is corrupted", rel_name(index)),
            format!("Write buffer header of segment {} carries generation {}.", e.generation, hdr.generation),
        ));
    }
    let mut page = [0u8; SIFT_BLCKSZ];
    let rel_nb = crate::store::host::try_rel_nblocks(index)?;
    for l in 0..SIFT_LANES {
        let mut blk = hdr.lanes[l].head;
        if blk == INVALID_BLOCK_NUMBER {
            return Err(corrupt_index_err(
                format!("sift index \"{}\" is corrupted", rel_name(index)),
                format!("Lane {l} of write buffer {} has no pages.", e.generation),
            ));
        }
        let mut npages = 0u32;
        while blk != INVALID_BLOCK_NUMBER {
            if npages > rel_nb {
                return Err(corrupt_index_err(
                    format!("sift index \"{}\" is corrupted", rel_name(index)),
                    format!("Lane {l} of write buffer {} is a cycle.", e.generation),
                ));
            }
            crate::lane::ops::lane_copy_page_rs(index, e.generation, blk, &mut page, hdrsize, None)?;
            check(&page, blk)?;
            blk = u32_at(&page, SIFT_PAGE_DATA_OFFSET);
            npages += 1;
        }
        if npages < hdr.lanes[l].npages {
            return Err(corrupt_index_err(
                format!("sift index \"{}\" is corrupted", rel_name(index)),
                format!(
                    "Lane {l} of write buffer {} has {npages} pages, its header {}.",
                    e.generation, hdr.lanes[l].npages
                ),
            ));
        }
    }
    Ok(())
}
pub(crate) unsafe fn sift_rs_f1_lane_flag_chains(
    index: *mut HostRel,
    entry: *const CSiftSegEntry,
    whole: bool,
) -> Result<(), SiftError> {
    crate::lane::ops::f1lt_flag_chains_rs(index, unsafe { &*entry }, whole)
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_lane_seal_open(
    index: *mut HostRel,
    rotate: bool,
    force: bool,
    hdrsize: usize,
    format: u16,
    flags: u16,
    limit: u32,
    has_records: *const c_void,
    sealed_out: *mut CSiftSegEntry,
    gen_out: *mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *gen_out = crate::lane::write::f1lt_seal_open_rs(
                index,
                rotate,
                force,
                hdrsize,
                format,
                flags,
                limit,
                has_records,
                sealed_out,
            )?;
            Ok(())
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_lane_refresh(
    index: *mut HostRel,
    hash: u32,
    what: *const c_char,
    hdrsize: usize,
    format: u16,
    flags: u16,
    make_room: *const c_void,
    gen_out: *mut u64,
    hdr_blk_out: *mut u32,
    seg_format_out: *mut u16,
    tail_out: *mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            crate::lane::write::f1lt_lane_refresh_rs(
                index,
                hash,
                what,
                hdrsize,
                format,
                flags,
                make_room,
                gen_out,
                hdr_blk_out,
                seg_format_out,
                tail_out,
            )
        })
    }
}
