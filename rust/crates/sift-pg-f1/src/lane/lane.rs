use crate::bm25::bm25::LaneCheck;
use crate::common::corrupt_index_err;
use crate::consts::{SIFT_BLCKSZ, SIFT_LANES, SIFT_PAGE_DATA_OFFSET};
use crate::store::host::page_set_used;
use crate::store::store::rel_name;
use crate::store::types::{CSiftExtent, CSiftSegEntry};
use core::mem::size_of;
use sift_abi::HostRel;
use sift_abi::bytes::{PageBytes, u32_at};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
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
/// Empties a page of a lane that keeps `hdrsize` bytes of its own after the link.
pub fn init_page(page: &mut PageBytes, hdrsize: usize) {
    let data = &mut page[SIFT_PAGE_DATA_OFFSET..];
    data[..hdrsize].fill(0);
    data[..4].copy_from_slice(&INVALID_BLOCK_NUMBER.to_ne_bytes());
    page_set_used(page, hdrsize);
}
pub unsafe extern "C" fn sift_lane_init_page(page: *mut u8, hdrsize: usize) {
    // SAFETY: C passes a page that it holds for writing.
    init_page(unsafe { &mut *page.cast::<PageBytes>() }, hdrsize);
}
pub fn sift_lane_init_header(page: &mut PageBytes, generation: u64, first: u32, nlanes: i32) {
    let mut hdr = CSiftWbufHeaderData {
        generation,
        lanes: [CSiftLaneData { head: INVALID_BLOCK_NUMBER, tail: INVALID_BLOCK_NUMBER, npages: 0 }; SIFT_LANES],
    };
    let nl = (nlanes.max(0) as usize).min(SIFT_LANES);
    for (l, slot) in hdr.lanes.iter_mut().enumerate().take(nl) {
        let blk = first + l as u32;
        *slot = CSiftLaneData { head: blk, tail: blk, npages: 1 };
    }
    crate::lane::ops::put_lane_hdr(page, &hdr);
    page_set_used(page, size_of::<CSiftWbufHeaderData>());
}
impl CSiftWbufHeaderData {
    /// The pages of all lanes.
    pub fn npages(&self) -> u32 {
        self.lanes.iter().map(|l| l.npages).sum()
    }
}
pub extern "C" fn sift_lane_npages(hdr: &CSiftWbufHeaderData) -> u32 {
    hdr.npages()
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f1_edit_regions(
    page: Option<PgRef<'_, u8>>,
    before: Option<PgRef<'_, u8>>,
    headlen: usize,
    old_lower: u16,
    new_lower: u16,
    extra_off: usize,
    extra_len: usize,
    extra: Option<PgRef<'_, u8>>,
    frag_out: Option<PgRef<'_, [u16; 2]>>,
) -> i32 {
    unsafe {
        let (pg, bef) = (
            crate::guard::opt_slice(page.map_or(core::ptr::null(), |p| p.as_ptr().cast_const()), SIFT_BLCKSZ),
            crate::guard::opt_slice(before.map_or(core::ptr::null(), |p| p.as_ptr().cast_const()), headlen),
        );
        let frags = crate::guard::opt_slice_mut(
            frag_out.map_or(core::ptr::null_mut(), PgRef::as_ptr),
            EDIT_HEAD_FRAGS + 1 + EDIT_APPEND_FRAGS,
        );
        let extra = crate::guard::opt_slice(extra.map_or(core::ptr::null(), |p| p.as_ptr().cast_const()), extra_len);
        edit_regions(pg, bef, old_lower, new_lower, extra_off, extra, frags)
    }
}
fn edit_regions(
    pg: &[u8],
    bef: &[u8],
    old_lower: u16,
    new_lower: u16,
    extra_off: usize,
    extra: &[u8],
    frags: &mut [[u16; 2]],
) -> i32 {
    let headlen = bef.len();
    let extra_len = extra.len();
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
    let mut n = delta(&pg[..headlen], Some(bef), 0, EDIT_HEAD_FRAGS, frags);
    if extra_len > 0 {
        if extra_off + extra_len <= usize::from(old_lower) {
            n += delta(&pg[extra_off..extra_off + extra_len], Some(extra), extra_off, 1, &mut frags[n..]);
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
/// The extents of the pages `blocks` and of the page `header`.
pub(crate) fn blocks_to_extents(mut blocks: Vec<u32>, header: u32) -> Vec<CSiftExtent> {
    blocks.push(header);
    blocks.sort_unstable();
    let mut exts: Vec<CSiftExtent> = Vec::with_capacity(blocks.len());
    for blk in blocks {
        if let Some(last) = exts.last_mut()
            && last.start + last.nblocks == blk
        {
            last.nblocks += 1;
        } else {
            exts.push(CSiftExtent { start: blk, nblocks: 1 });
        }
    }
    exts
}
fn lane_step(index: &HostRel, generation: u64, steps: &mut u32) -> Result<(), SiftError> {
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
pub(crate) fn lane_block_list(index: &HostRel, entry: &CSiftSegEntry) -> Result<Vec<u32>, SiftError> {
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
/// Checks the chains of the write buffer `e` and passes each page, with its block, to `check`.
pub fn sift_lane_verify(
    index: &HostRel,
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
