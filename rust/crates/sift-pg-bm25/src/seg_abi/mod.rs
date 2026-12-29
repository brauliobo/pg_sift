use core::ffi::c_int;
mod host_externs;
mod types;
pub(crate) use crate::consts::{
    SIFT_ATTR_MAXCOLS, SIFT_BLK_PAGES, SIFT_BLK_SHIFT, SIFT_BLKS_PER_SB, SIFT_FIELD_BASE,
    SIFT_KERN_PAD, SIFT_MAX_FIELDS, SIFT_MAX_OFFSET, SIFT_MAX_TERM_BYTES, SIFT_SB_SHIFT,
    SIFT_SEC_DICT, SIFT_SEG_DIRTY, SIFT_SEG_POSITIONS, SIFT_SIMD_ALIGN, SIFT_TERM_INLINE,
    SIFT_TERM_POS,
};
pub(crate) use host_externs::*;
pub(crate) use sift_pg_base::abi::consts::{SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES};
pub use types::*;
pub(crate) const SIFT_MAX_BM25_FIELDS: usize = 16;
pub(crate) const SIFT_SEGFMT_RANKBITS: u8 = 1;
pub(crate) const SIFT_SEGFMT_LIVEROWS: u8 = 2;
pub(crate) const SIFT_SEGFMT_PACKED: u8 = 3;
pub(crate) const SIFT_SEGFMT_POSBLK: u8 = 4;
pub(crate) const SIFT_SEGFMT_ATTR: u8 = 5;
pub(crate) const SIFT_SEGFMT_FIELDDL: u8 = 6;
pub(crate) const SIFT_SEGFMT_FIELDLIVE: u8 = 9;
pub(crate) const SIFT_SEGFMT_F21: u8 = 10;
pub use sift_pg_base::abi::consts_shared::{SIFT_NSECTIONS, SIFT_SEGFMT_FMT11};
pub const SIFT_BM25_SEGFMT_MAX: u8 = SIFT_SEGFMT_FMT11;

/// Capability view over on-disk BM25 segment format versions (`1.4` / `1.6` / `1.8` / `1.11` / future).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) struct SegFormat(pub(crate) u8);

impl SegFormat {
    #[inline]
    pub(crate) const fn has_packed(self) -> bool {
        self.0 >= SIFT_SEGFMT_PACKED
    }
    #[inline]
    pub(crate) const fn has_posblk(self) -> bool {
        self.0 >= SIFT_SEGFMT_POSBLK
    }
    #[inline]
    pub(crate) const fn has_f21(self) -> bool {
        self.0 >= SIFT_SEGFMT_F21
    }
    #[inline]
    pub(crate) const fn has_fmt11(self) -> bool {
        self.0 >= SIFT_SEGFMT_FMT11
    }
}
pub(crate) const SIFT_WRITE_SEGFMT: u8 = if cfg!(feature = "host-embed") {
    SIFT_SEGFMT_RANKBITS
} else {
    SIFT_SEGFMT_POSBLK
};
pub const SIFT_SEC_DOCMAP: usize = 0;
pub const SIFT_SEC_POSTINGS: usize = 1;

pub(crate) const SIFT_ATTR_NOROWS: u8 = 1;
pub(crate) const SIFT_ATTR_NOUNK: u8 = 2;
pub(crate) const SIFT_ATTR_MAXWIDTH: u8 = 56;
pub(crate) const SIFT_ATTR_RAW: u8 = 64;
pub(crate) const SIFT_ATTR_ZONES: u32 = 1 << 31;
pub(crate) const SIFT_ATTR_HAS_FIELDDL: u32 = 1 << 30;
pub(crate) const SIFT_FIELDDL_MAGIC: u32 = 0x4644_4C32;
pub(crate) const SIFT_AV_VALUE: u8 = 0;
pub(crate) const SIFT_AV_NULL: u8 = 1;
pub(crate) const SIFT_AV_UNKNOWN: u8 = 2;
pub(crate) const SIFT_AT_EQ: c_int = 0;
pub(crate) const SIFT_AT_NE: c_int = 1;
pub(crate) const SIFT_AT_LT: c_int = 2;
pub(crate) const SIFT_AT_LE: c_int = 3;
pub(crate) const SIFT_AT_GT: c_int = 4;
pub(crate) const SIFT_AT_GE: c_int = 5;
pub(crate) const SIFT_AT_IN: c_int = 6;
pub(crate) const SIFT_AT_NOT_IN: c_int = 7;
pub(crate) const SIFT_AT_ISNULL: c_int = 8;
pub(crate) const SIFT_AT_NOTNULL: c_int = 9;
pub(crate) const SIFT_DOCDIR_WINDOW: u32 = 64;
pub(crate) const SIFT_DOCDIR_RANKS: u32 = 64;
pub(crate) const SIFT_DIRTY_WINDOW: u32 = 256;
pub(crate) const SIFT_DL_CODE_SHIFT: u32 = 30;
pub(crate) const SIFT_SEGCACHE_ATTRDIR: c_int = 2;
pub(crate) use sift_bm25::segment::{dl_code_bits, dl_row_bytes};
#[inline]
pub(crate) const fn attr_row_bytes(n: usize, width: u8) -> u64 {
    let bits = (n as u64) * (width as u64);
    bits.div_ceil(8) + if width == SIFT_ATTR_RAW { n as u64 } else { 0 }
}
#[inline]
pub(crate) const fn sift_key_block(k: u64) -> u32 {
    (k >> 16) as u32
}
#[inline]
pub(crate) const fn sift_block_sb(blk: u32) -> u32 {
    blk >> SIFT_SB_SHIFT
}
#[inline]
pub(crate) const fn sift_field_term(b: u8, nfields: usize) -> bool {
    b >= SIFT_FIELD_BASE && ((b - SIFT_FIELD_BASE) as usize) < nfields
}
#[inline]
pub(crate) const fn live2_dirty_start(h: &CSiftLive2HeaderData) -> u64 {
    let bm = (h.nsb as u64).div_ceil(8);
    let aligned = (bm + 7) & !7;
    h.reg_off.saturating_sub(aligned)
}
#[inline]
pub(crate) const fn live_start(nsb: u32) -> u64 {
    let raw = 8 + (nsb as u64).div_ceil(8);
    (raw + 7) & !7
}
#[inline]
pub(crate) fn seg_live_of(seg: &CSiftSegment) -> CSiftLive {
    let h = unsafe { &*seg.hdr };
    CSiftLive {
        index: seg.index,
        seg_gen: seg.entry.seg_gen,
        first: h.live_first,
        npages: h.live_npages,
        nsb: h.sb_hi - h.sb_lo + 1,
        nbits: h.ndocs,
    }
}
pub(crate) use sift_simd::popcount_u64 as pc64;
