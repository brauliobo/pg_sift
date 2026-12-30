use crate::wire::{SIFT_BOUND_TID_MAX, read_u16, read_u32, read_u64};
use sift_host::SiftError;

pub const SIFT_PEND_DEL_FOLD_PAGES: usize = 4;

pub const SIFT_PD_TID_MASK: u64 = SIFT_BOUND_TID_MAX;
pub const SIFT_PD_TID_UPDATED: u64 = 1u64 << 63;
pub const SIFT_PD_TID_SUCC: u64 = 1u64 << 62;

pub(crate) const SIFT_PEND_DEL_HDR_SIZE: usize = 32;
pub(crate) const SIFT_PEND_DEL_REC_SIZE: usize = 16;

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
