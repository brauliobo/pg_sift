pub use sift_bm25::seg_abi_consts::*;
mod types;
pub(crate) use crate::consts::{
    SIFT_ATTR_MAXCOLS, SIFT_BLK_PAGES, SIFT_BLK_SHIFT, SIFT_BLKS_PER_SB, SIFT_FIELD_BASE, SIFT_KERN_PAD,
    SIFT_MAX_FIELDS, SIFT_MAX_OFFSET, SIFT_MAX_TERM_BYTES, SIFT_SB_SHIFT, SIFT_SEC_DICT, SIFT_SEG_DIRTY,
    SIFT_SEG_POSITIONS, SIFT_SIMD_ALIGN, SIFT_TERM_INLINE, SIFT_TERM_POS,
};
pub(crate) use crate::dispatch::io::seg_bad_format_err;
pub(crate) use crate::dispatch::io::{
    seg_bump_dead_windows, seg_corrupt_hdr, seg_corrupt_msg, seg_live_copy, seg_live_dirty, seg_live_ndead,
    seg_live_write, seg_live2_dead, seg_live2_dirty, seg_live2_header, seg_live2_region, seg_live2_set_dead,
    seg_live2_write, seg_maint_budget, seg_note_docdir_read, seg_read_header, seg_sr_init, seg_sr_read, seg_sr_release,
    seg_sr_unlock, seg_sw_begin, seg_sw_finish, seg_sw_tell, seg_sw_write, seg_test_segfmt, seg_wt_bm25_f21,
    seg_wt_write_seghdr, segcache_get, segcache_has, segcache_ready,
};
pub(crate) use crate::dispatch::stats::seg_note_stream_docs;
pub(crate) use sift_pg_base::abi::consts::{SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES};
pub use sift_pg_base::abi::consts_shared::{SIFT_NSECTIONS, SIFT_SEGFMT_FMT11};
pub use types::*;
pub type PageMask = [u64; SIFT_PAGEMASK_WORDS];
pub use sift_bm25::segment::masks::{OffsetMask, PageMask as GroupPages};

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
pub const SIFT_BM25_SEGFMT_MAX: u8 = SIFT_SEGFMT_FMT11;
pub const SIFT_WRITE_SEGFMT: u8 = if cfg!(feature = "host-embed") { SIFT_SEGFMT_RANKBITS } else { SIFT_SEGFMT_POSBLK };
