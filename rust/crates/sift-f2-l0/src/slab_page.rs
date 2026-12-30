use sift_abi::bytes::{put_u16_at, put_u32_at, put_u64_at, u16_at, u64_at};
use sift_abi::xid::fxid_older;
use sift_f2_wire::page::{BLCKSZ, SiftPageType};
use sift_f2_wire::page_append::{PageAppend, PageInit};
use sift_host::SiftError;

use crate::batch_wire::BatchHeader;
use crate::l0_wire::{
    L0SlabPageHeader, SIFT_L0_SLAB_HDR_SIZE, SIFT_L0_SLAB_MAGIC, SIFT_L0_SLAB_REV, SIFT_L0_SLAB_SEALED,
};
use crate::wire::INVALID_FULL_XID;

const FLAGS_OFF: usize = 4;
const NBATCHES_OFF: usize = 6;
const PAGE_ROWS_OFF: usize = 16;
const CHAIN_ROWS_OFF: usize = 20;
pub(crate) const MIN_XID_OFF: usize = 24;
pub(crate) const MAX_XID_OFF: usize = 32;

/// A slab page which an append starts.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct NewSlab {
    pub generation: u64,
    pub part_id: u32,
    pub prev_blk: u32,
    pub chain_pages: u16,
    pub flags: u16,
}

/// A batch to put on a slab page, as the write and its replay both do.
#[derive(Copy, Clone, Debug)]
pub struct SlabAppend<'b> {
    pub new_page: Option<NewSlab>,
    pub batch: &'b [u8],
    pub fxid: u64,
    pub chain_rows: u32,
    pub seal: bool,
}

/// A [`SlabAppend`] with its room on the page checked.
#[derive(Debug)]
pub struct ReadySlabAppend<'p, 'b> {
    room: PageAppend<'p, 'b>,
    append: SlabAppend<'b>,
    nrows: u16,
}

/// Widens the transaction range at `min_off` and `max_off`, where 0 is no transaction yet.
#[inline]
pub(crate) fn widen_xids(payload: &mut [u8], min_off: usize, max_off: usize, min: u64, max: u64) {
    let (low, high) = (u64_at(payload, min_off), u64_at(payload, max_off));
    put_u64_at(payload, min_off, fxid_older(low, min));
    if max != INVALID_FULL_XID && (high == INVALID_FULL_XID || max > high) {
        put_u64_at(payload, max_off, max);
    }
}

impl<'b> SlabAppend<'b> {
    /// Checks everything that could fail, and leaves the page as it is.
    pub fn ready<'p>(self, page: &'p mut [u8; BLCKSZ]) -> Result<ReadySlabAppend<'p, 'b>, SiftError> {
        let init = self.new_page.map(|new| PageInit {
            page_type: SiftPageType::L0Slab,
            generation: new.generation,
            part_id: new.part_id,
        });
        Ok(ReadySlabAppend {
            nrows: BatchHeader::read(self.batch)?.nrows,
            room: PageAppend::new(page, init, SIFT_L0_SLAB_HDR_SIZE, self.batch)?,
            append: self,
        })
    }
}

impl ReadySlabAppend<'_, '_> {
    /// Puts the batch on the page. This cannot fail and allocates nothing.
    pub fn apply(self) {
        let append = self.append;
        self.room.apply(|payload| {
            if let Some(new) = append.new_page {
                let header = L0SlabPageHeader {
                    magic: SIFT_L0_SLAB_MAGIC,
                    flags: new.flags,
                    link_blk: new.prev_blk,
                    chain_pages: new.chain_pages,
                    ..L0SlabPageHeader::default()
                };
                header.encode(payload);
            }
            let nbatches = u16_at(payload, NBATCHES_OFF).wrapping_add(1);
            let page_rows = u16_at(payload, PAGE_ROWS_OFF).wrapping_add(self.nrows);
            let flags = u16_at(payload, FLAGS_OFF);
            put_u16_at(payload, NBATCHES_OFF, nbatches);
            put_u16_at(payload, PAGE_ROWS_OFF, page_rows);
            widen_xids(payload, MIN_XID_OFF, MAX_XID_OFF, append.fxid, append.fxid);
            if flags & SIFT_L0_SLAB_REV != 0 {
                put_u32_at(payload, CHAIN_ROWS_OFF, append.chain_rows);
            }
            if append.seal {
                put_u16_at(payload, FLAGS_OFF, flags | SIFT_L0_SLAB_SEALED);
            }
        });
    }
}
