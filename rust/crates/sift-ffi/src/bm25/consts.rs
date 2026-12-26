//! Shared C-ABI constants for `bm25`.

pub(crate) const BLK_RAW: u8 = 0x80;
pub(crate) const SIFT_BLKS_PER_SB: usize = 16;
pub(crate) const SIFT_BLK_PAGES: usize = 16;
pub(crate) const SIFT_FIELD_BASE: u8 = 0x10;
pub(crate) const SIFT_FST_MAGIC: u32 = 0x4653_5431;
pub(crate) const SIFT_FST_VERSION: u32 = 1;
pub(crate) const SIFT_GRP_MAXTIDS: usize = 256 * 512;
pub(crate) const SIFT_KERN_PAD: usize = 64;
pub(crate) const SIFT_LIVE2_BOUNDS_MAX: u32 = 2048;
pub(crate) const SIFT_SEC_DICT: usize = 2;
pub(crate) const SIFT_SEC_DICTIDX: usize = 3;
pub(crate) const SIFT_SIMD_ALIGN: usize = 64;
pub(crate) const SIFT_STEM_TS: u8 = 2;
pub(crate) const SIFT_TERM_ALL_TF1: u8 = 0x04;
pub(crate) const SIFT_TERM_FMT11: u8 = 0x80;
pub(crate) const SIFT_TERM_INLINE: u8 = 0x02;
pub(crate) const SIFT_TERM_POS: u8 = 0x08;
pub(crate) const SIFT_TERM_SPARSE: u8 = 0x01;
pub(crate) const SQ_FUZZY: u32 = 4;
pub(crate) const SQ_REGEX: u32 = 3;
