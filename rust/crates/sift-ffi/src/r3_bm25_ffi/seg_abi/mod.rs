//! Shared `#[repr(C)]` segment ABI types and zero-longjmp host callback
//! declarations for `r3_bm25_ffi::{writer, segment, liveness, livestream}`.

use core::ffi::c_int;

mod host_externs;
mod types;

pub(crate) use host_externs::*;
pub use types::*;

pub(crate) const SIFT_SB_SHIFT: u32 = if cfg!(feature = "sb-shift-3") { 3 } else { 8 };
pub(crate) const SIFT_SB_PAGES: usize = 1 << SIFT_SB_SHIFT;
pub(crate) const SIFT_BLK_SHIFT: u32 = if SIFT_SB_SHIFT < 4 { SIFT_SB_SHIFT } else { 4 };
pub(crate) const SIFT_BLK_PAGES: usize = 1 << SIFT_BLK_SHIFT;
#[allow(dead_code)]
pub(crate) const SIFT_BLKS_PER_SB: usize = SIFT_SB_PAGES / SIFT_BLK_PAGES;
pub(crate) const SIFT_PAGEMASK_WORDS: usize = SIFT_SB_PAGES.div_ceil(64);
pub(crate) const SIFT_SIMD_ALIGN: usize = 64;
pub(crate) const SIFT_KERN_PAD: usize = 64;
pub(crate) const SIFT_MAX_OFFSET: usize = 291;
pub(crate) const SIFT_MAX_TERM_BYTES: usize = 255;
pub(crate) const SIFT_MAX_FIELDS: usize = 14;
pub(crate) const SIFT_MAX_BM25_FIELDS: usize = 16;
pub(crate) const SIFT_ATTR_MAXCOLS: usize = 8;
pub(crate) const SIFT_FIELD_BASE: u8 = 0x10;
pub(crate) const SIFT_SR_PINS: usize = 8;

pub(crate) const SIFT_SEG_DIRTY: u16 = 0x0001;
pub(crate) const SIFT_SEG_POSITIONS: u16 = 0x0002;

pub(crate) const SIFT_SEGFMT_RANKBITS: u8 = 1;
pub(crate) const SIFT_SEGFMT_LIVEROWS: u8 = 2;
pub(crate) const SIFT_SEGFMT_PACKED: u8 = 3;
pub(crate) const SIFT_SEGFMT_POSBLK: u8 = 4;
pub(crate) const SIFT_SEGFMT_ATTR: u8 = 5;
pub(crate) const SIFT_SEGFMT_FIELDDL: u8 = 6;
pub(crate) const SIFT_SEGFMT_FIELDLIVE: u8 = 9;
pub(crate) const SIFT_SEGFMT_F21: u8 = 10;
pub(crate) const SIFT_SEGFMT_FMT11: u8 = 11;
pub(crate) const SIFT_BM25_SEGFMT_MAX: u8 = SIFT_SEGFMT_FMT11;
pub(crate) const SIFT_WRITE_SEGFMT: u8 = if cfg!(feature = "host-embed") {
    SIFT_SEGFMT_RANKBITS
} else {
    SIFT_SEGFMT_POSBLK
};

pub(crate) const SIFT_SEC_DOCMAP: usize = 0;
pub(crate) const SIFT_SEC_POSTINGS: usize = 1;
pub(crate) const SIFT_SEC_DICT: usize = 2;
pub(crate) const SIFT_NSECTIONS: usize = 4;

pub(crate) const SIFT_TERM_INLINE: u8 = 0x02;
pub(crate) const SIFT_TERM_POS: u8 = 0x08;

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

#[inline]
pub(crate) const fn dl_code_bits(code: c_int) -> usize {
    16usize >> (code as u32)
}

#[inline]
pub(crate) const fn dl_row_bytes(code: c_int, n: usize) -> usize {
    (n * dl_code_bits(code)).div_ceil(8)
}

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
pub(crate) unsafe fn seg_live_of(seg: &CSiftSegment) -> CSiftLive {
    // SAFETY: `seg.hdr` is valid for any opened `SiftSegment`.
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

#[inline]
pub(crate) fn pc64(x: u64) -> u32 {
    sift_simd::popcount_u64(x)
}
