use crate::wire::{SIFT_BOUND_TID_MAX, put_u32, put_u64};

pub(crate) const SIFT_PEND_DEL_MAGIC: u32 = 0x5044_454C; // "PDEL"
pub(crate) const SIFT_PEND_DEL_SHARD_DIR: u16 = 1 << 1;
pub(crate) const SIFT_PEND_DEL_REV: u16 = 1 << 2;
pub(crate) const SIFT_PEND_DEL_PLAIN: u16 = 1 << 4;
pub const SIFT_PEND_DEL_FOLD_PAGES: usize = 4;
pub(crate) const SIFT_PEND_DEL_PAGES_SHIFT: u16 = 8;
pub(crate) const SIFT_PEND_DEL_PAGES_MASK: u16 = 0xFF00;

pub const SIFT_PD_TID_MASK: u64 = SIFT_BOUND_TID_MAX;
pub const SIFT_PD_TID_UPDATED: u64 = 1u64 << 63;
pub const SIFT_PD_TID_SUCC: u64 = 1u64 << 62;

pub(crate) const SIFT_PEND_DEL_HDR_SIZE: usize = 32;
pub(crate) const SIFT_PEND_DEL_REC_SIZE: usize = 16;

#[inline]
pub(crate) const fn pd_set_chain_pages(flags: u16, pages: u16) -> u16 {
    let clamped = if pages > 255 { 255 } else { pages };
    (flags & !SIFT_PEND_DEL_PAGES_MASK) | (clamped << SIFT_PEND_DEL_PAGES_SHIFT)
}

/// Wire 16-byte `SiftPendDelRec`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PendDelRec {
    pub tid: u64,
    pub xmax: u32,
    pub cmax: u32,
}

impl PendDelRec {
    #[inline]
    pub(crate) const fn is_succ(self) -> bool {
        (self.tid & SIFT_PD_TID_SUCC) != 0
    }

    #[inline]
    pub(crate) const fn raw_tid(self) -> u64 {
        self.tid & SIFT_PD_TID_MASK
    }

    pub fn encode(self, dst: &mut [u8]) {
        put_u64(dst, 0, self.tid);
        put_u32(dst, 8, self.xmax);
        put_u32(dst, 12, self.cmax);
    }
}
