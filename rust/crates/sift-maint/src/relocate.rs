//! Block references of segment pages that move to other blocks.

use crate::tomb::{
    PAGE_PD_LOWER_OFF, SEGHDR_EXTENTS_OFF, SEGHDR_LIVE_FIRST_OFF, SEGHDR_LIVE_NPAGES_OFF, SEGHDR_NEXTENTS_OFF,
    SIFT_PAGE_DATA_OFF,
};
use sift_abi::bytes::{PageBytes, put_u16_at, put_u32_at, put_u64_at, u32_at};
use sift_abi::ffi::CSiftExtent;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_host::SiftError;
use sift_host::pg_consts::SIFT_LANES;

const DATA: usize = SIFT_PAGE_DATA_OFF;
const LANES: usize = DATA + 8;
const LANE_BYTES: usize = 12;

/// The old and new blocks of one segment.
#[derive(Debug)]
pub struct RelocMap {
    old: Vec<CSiftExtent>,
    fresh: Vec<CSiftExtent>,
    by_start: Vec<usize>,
}

impl RelocMap {
    /// `old[i]` moves to `fresh[i]`, which has the same length.
    pub fn new(old: Vec<CSiftExtent>, fresh: Vec<CSiftExtent>) -> Self {
        let mut by_start: Vec<usize> = (0..old.len()).collect();
        sift_host::sort::sort_unstable_by_key(&mut by_start[..], |&i| old[i].start);
        Self { old, fresh, by_start }
    }

    pub fn remap(&self, blk: u32) -> Result<u32, SiftError> {
        if blk == INVALID_BLOCK_NUMBER {
            return Ok(blk);
        }
        let after = self.by_start.partition_point(|&i| self.old[i].start <= blk);
        self.by_start[..after]
            .last()
            .filter(|&&i| blk - self.old[i].start < self.old[i].nblocks)
            .map(|&i| self.fresh[i].start + (blk - self.old[i].start))
            .ok_or_else(|| {
                SiftError::corrupt_index(format!("sift: a segment page references block {blk} outside its segment"))
            })
    }

    fn remap_at(&self, page: &mut PageBytes, off: usize) -> Result<(), SiftError> {
        let blk = self.remap(u32_at(page, off))?;
        put_u32_at(page, off, blk);
        Ok(())
    }
}

/// Moves a segment header to `generation` with the data extents `data`.
pub fn relocate_segment_header(
    page: &mut PageBytes,
    generation: u64,
    data: &[CSiftExtent],
    map: &RelocMap,
) -> Result<(), SiftError> {
    put_u64_at(page, DATA, generation);
    put_u32_at(page, DATA + SEGHDR_NEXTENTS_OFF, data.len() as u32);
    let first = DATA + SEGHDR_EXTENTS_OFF;
    let end = first + size_of_val(data);
    for (slot, e) in page[first..end].chunks_exact_mut(size_of::<CSiftExtent>()).zip(data) {
        put_u32_at(slot, 0, e.start);
        put_u32_at(slot, 4, e.nblocks);
    }
    put_u16_at(page, PAGE_PD_LOWER_OFF, end as u16);
    if u32_at(page, DATA + SEGHDR_LIVE_NPAGES_OFF) > 0 {
        map.remap_at(page, DATA + SEGHDR_LIVE_FIRST_OFF)?;
    }
    Ok(())
}

/// Moves a write buffer header to `generation`.
pub fn relocate_lane_header(page: &mut PageBytes, generation: u64, map: &RelocMap) -> Result<(), SiftError> {
    put_u64_at(page, DATA, generation);
    for lane in (0..SIFT_LANES).map(|i| LANES + i * LANE_BYTES) {
        map.remap_at(page, lane)?;
        map.remap_at(page, lane + 4)?;
    }
    Ok(())
}

/// Moves the link of a lane page to the next page.
pub fn relocate_lane_link(page: &mut PageBytes, map: &RelocMap) -> Result<(), SiftError> {
    map.remap_at(page, DATA)
}
