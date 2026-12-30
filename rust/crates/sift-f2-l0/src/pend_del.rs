use sift_abi::bytes::u16_at;
use sift_f2_wire::abi_consts::preagg_scope::SIFT_PEND_DEL_MAGIC;
use sift_f2_wire::abi_consts::shared::SIFT_PEND_DEL_CAP;
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_PAYLOAD, SiftPageType};
use sift_f2_wire::page_append::{PageAppend, PageInit};
use sift_host::SiftError;

use crate::slab_page::widen_xids;
use crate::wire::{SIFT_BOUND_TID_MAX, put_u16, put_u32, read_u16, read_u32, read_u64};

pub const SIFT_PEND_DEL_FOLD_PAGES: usize = 4;

pub const SIFT_PD_TID_MASK: u64 = SIFT_BOUND_TID_MAX;
pub const SIFT_PD_TID_UPDATED: u64 = 1u64 << 63;
pub const SIFT_PD_TID_SUCC: u64 = 1u64 << 62;

pub(crate) const SIFT_PEND_DEL_HDR_SIZE: usize = 32;
pub(crate) const SIFT_PEND_DEL_REC_SIZE: usize = 16;
const _: () = assert!(SIFT_PEND_DEL_HDR_SIZE + SIFT_PEND_DEL_CAP * SIFT_PEND_DEL_REC_SIZE <= SIFT_PAGE_PAYLOAD);

/// Wire 32-byte header of `SiftPendDelPageData`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PendDelPageHeader {
    pub magic: u32,
    pub flags: u16,
    pub nrecs: u16,
    pub crc32c: u32,
    pub link_blk: u32,
    pub min_xid: u64,
    pub max_xid: u64,
}

impl PendDelPageHeader {
    pub fn decode(buf: &[u8]) -> Result<Self, SiftError> {
        Ok(Self {
            magic: read_u32(buf, 0)?,
            flags: read_u16(buf, 4)?,
            nrecs: read_u16(buf, 6)?,
            crc32c: read_u32(buf, 8)?,
            link_blk: read_u32(buf, 12)?,
            min_xid: read_u64(buf, 16)?,
            max_xid: read_u64(buf, 24)?,
        })
    }
}

/// Wire 16-byte `SiftPendDelRec`.
pub use sift_f2_wire::common::PendDelRec;

const FLAGS_OFF: usize = 4;
const NRECS_OFF: usize = 6;
const PREV_BLK_OFF: usize = 12;
const MIN_XID_OFF: usize = 16;
const MAX_XID_OFF: usize = 24;

/// A page of pending deletes which an append starts.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct NewPendDelPage {
    pub generation: u64,
    pub part_id: u32,
    pub prev_blk: u32,
}

/// Deletes to put on a page, as the write and its replay both do: `encoded` holds the records,
/// runs of updates folded, which stand for `nrecs` deletes.
#[derive(Copy, Clone, Debug)]
pub struct PendDelAppend<'b> {
    pub new_page: Option<NewPendDelPage>,
    pub encoded: &'b [u8],
    pub nrecs: u16,
    pub flags: u16,
    pub min_xid: u64,
    pub max_xid: u64,
}

/// A [`PendDelAppend`] with its room on the page checked.
#[derive(Debug)]
pub struct ReadyPendDelAppend<'p, 'b> {
    room: PageAppend<'p, 'b>,
    append: PendDelAppend<'b>,
}

impl<'b> PendDelAppend<'b> {
    /// Checks everything that could fail, and leaves the page as it is.
    pub fn ready<'p>(self, page: &'p mut [u8; BLCKSZ]) -> Result<ReadyPendDelAppend<'p, 'b>, SiftError> {
        let init = self.new_page.map(|new| PageInit {
            page_type: SiftPageType::PendDel,
            generation: new.generation,
            part_id: new.part_id,
        });
        let room = PageAppend::new(page, init, SIFT_PEND_DEL_HDR_SIZE, self.encoded)?;
        let held = room.used() - SIFT_PEND_DEL_HDR_SIZE;
        if !held.is_multiple_of(SIFT_PEND_DEL_REC_SIZE) || !self.encoded.len().is_multiple_of(SIFT_PEND_DEL_REC_SIZE) {
            return Err(SiftError::corrupt_index(format!(
                "a page of pending deletes holds {held} bytes of records, and an append {}",
                self.encoded.len()
            )));
        }
        Ok(ReadyPendDelAppend { room, append: self })
    }
}

impl ReadyPendDelAppend<'_, '_> {
    /// Puts the deletes on the page. This cannot fail and allocates nothing.
    pub fn apply(self) {
        let append = self.append;
        self.room.apply(|payload| {
            if let Some(new) = append.new_page {
                put_u32(payload, 0, SIFT_PEND_DEL_MAGIC);
                put_u32(payload, PREV_BLK_OFF, new.prev_blk);
            }
            let nrecs = u16_at(payload, NRECS_OFF).wrapping_add(append.nrecs);
            let flags = u16_at(payload, FLAGS_OFF) | append.flags;
            put_u16(payload, NRECS_OFF, nrecs);
            put_u16(payload, FLAGS_OFF, flags);
            widen_xids(payload, MIN_XID_OFF, MAX_XID_OFF, append.min_xid, append.max_xid);
        });
    }
}
