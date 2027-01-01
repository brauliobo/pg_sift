use sift_host::SiftError;

use super::group::{GroupRows, collect_rows, group_error};
use crate::bitmap::blob::EfBlock;
use crate::bitmap::ffi_wrap::GroupBuilder;
use crate::bitmap::{SiftTid, tid_blk, tid_gid, tid_off, w_for};
use crate::segment::masks::PageMasks;
use crate::{SIFT_SB_PAGES, SIFT_SB_SHIFT};

fn corrupt(detail: &str) -> SiftError {
    SiftError::corrupt_data(detail)
}

/// The postings of a rare term: blocks of ascending keys, of which one is decoded at a time.
#[derive(Clone, Debug)]
pub struct ListBlocks {
    offset_bits: u32,
    count: u32,
    /// The next posting to hand out.
    next: u32,
    /// Where the next block starts in the bytes, and the last key before it.
    at: usize,
    last_key: u64,
    decoded: Vec<SiftTid>,
    decoded_from: u32,
}

impl ListBlocks {
    /// `count` postings in blocks that follow `last_key`.
    pub const fn new(offset_bits: u32, count: u32, last_key: u64) -> Self {
        Self { offset_bits, count, next: 0, at: 0, last_key, decoded: Vec::new(), decoded_from: 0 }
    }

    pub const fn is_at_end(&self) -> bool {
        self.next == self.count
    }

    pub fn rewind(&mut self, last_key: u64) {
        self.next = 0;
        self.at = 0;
        self.last_key = last_key;
        self.decoded.clear();
        self.decoded_from = 0;
    }

    const fn decoded_to(&self) -> u32 {
        self.decoded_from + self.decoded.len() as u32
    }

    fn header(&self, bytes: &[u8]) -> Result<EfBlock, SiftError> {
        EfBlock::read(bytes, self.at, self.last_key, self.count - self.next, 1 << (32 + self.offset_bits))
    }

    /// Decodes the next block that reaches superblock `sb`. False at the end.
    fn load(&mut self, bytes: &[u8], sb: u32) -> Result<bool, SiftError> {
        while self.next < self.count {
            let block = self.header(bytes)?;
            self.at = block.end;
            self.last_key = block.last_key();
            self.decoded.clear();
            self.decoded_from = self.next;
            if self.last_key >> self.offset_bits >> SIFT_SB_SHIFT < u64::from(sb) {
                self.next += block.count;
                self.decoded_from = self.next;
                continue;
            }
            block.decode_slice(bytes, self.offset_bits, 0, 0, block.count, |tid| self.decoded.push(tid))?;
            return Ok(true);
        }
        Ok(false)
    }

    /// The next group at or after `sb`. Groups come in ascending order, each once.
    pub fn seek<'a>(
        &mut self,
        bytes: &[u8],
        sb: u32,
        rows: &'a mut Vec<u8>,
    ) -> Result<Option<GroupRows<'a>>, SiftError> {
        loop {
            let left = &self.decoded[(self.next - self.decoded_from) as usize..];
            self.next += left.partition_point(|&tid| tid_gid(tid) < sb) as u32;
            if self.next < self.decoded_to() {
                break;
            }
            if !self.load(bytes, sb)? {
                return Ok(None);
            }
        }
        let (rank, width) = (self.next, w_for(1 << self.offset_bits));
        let found = tid_gid(self.decoded[(self.next - self.decoded_from) as usize]);
        if found < sb {
            return Err(corrupt(crate::damage::LIST_BLOCK_POSTINGS_ARE_NOT_STRICTLY_INCREASING));
        }
        let sb = found;
        let mut built = GroupBuilder::new(width, collect_rows(rows, width)).map_err(group_error)?;
        loop {
            let left = &self.decoded[(self.next - self.decoded_from) as usize..];
            let mut taken = 0_usize;
            for &tid in left {
                if tid_gid(tid) != sb {
                    break;
                }
                built.add(tid_blk(tid) & (SIFT_SB_PAGES as u32 - 1), tid_off(tid) - 1).map_err(group_error)?;
                taken += 1;
            }
            self.next += taken as u32;
            if self.next < self.decoded_to() || !self.load(bytes, sb)? {
                break;
            }
        }
        let pages = built.finish();
        Ok(Some(GroupRows { sb, width, pages, rows: &rows[..], rank, count: self.next - rank }))
    }

    /// Like `seek`, but writes `(page, offset)` bits directly into `masks` without an intermediate byte bitmap.
    /// When an entire encoded block lies within one superblock, decodes straight from Elias-Fano into `masks`.
    /// Returns `(sb, rank, count)`.
    pub fn seek_masks(
        &mut self,
        bytes: &[u8],
        sb: u32,
        masks: &mut PageMasks,
    ) -> Result<Option<(u32, u32, u32)>, SiftError> {
        let mut group = None;
        let mut built = masks.start_build();
        while self.next < self.count {
            if self.next < self.decoded_to() {
                let left = &self.decoded[(self.next - self.decoded_from) as usize..];
                for &tid in left {
                    let gid = tid_gid(tid);
                    if gid >= sb {
                        let (found, rank) = *group.get_or_insert((gid, self.next));
                        if gid != found {
                            return Ok(Some((found, rank, self.next - rank)));
                        }
                        if !built.add(tid_blk(tid) & (SIFT_SB_PAGES as u32 - 1), tid_off(tid) - 1) {
                            return Err(corrupt(crate::damage::GROUPED_ARRAY_ENTRY_LIES_OUTSIDE_ITS_PAGE_BITMAP));
                        }
                    }
                    self.next += 1;
                }
                continue;
            }
            let block = self.header(bytes)?;
            let first = (block.first_key >> self.offset_bits >> SIFT_SB_SHIFT) as u32;
            if group.is_some_and(|(found, _)| first > found) {
                break;
            }
            let last_key = block.last_key();
            let last = (last_key >> self.offset_bits >> SIFT_SB_SHIFT) as u32;
            if last >= sb && first != last {
                self.load(bytes, sb)?;
                continue;
            }
            self.at = block.end;
            self.last_key = last_key;
            if first >= sb {
                group.get_or_insert((first, self.next));
                block.decode_masks(bytes, self.offset_bits, &mut built)?;
            }
            self.next += block.count;
            self.decoded.clear();
            self.decoded_from = self.next;
        }
        Ok(group.map(|(found, rank)| (found, rank, self.next - rank)))
    }
}
