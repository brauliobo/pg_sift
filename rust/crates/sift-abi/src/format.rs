//! On-disk format codes and geometry shared by the storage crates.

pub const MAX_DIRECTORY_SEGMENTS: usize = 32_768;
pub const MAX_LOCKED_PAGES: usize = 32;

pub const SIFT_F2_FMT_2_0: u16 = 0;
pub const SIFT_F2_FMT_2_1: u16 = 1;
pub const SIFT_F2_FMT_2_3: u16 = 3;
pub const SIFT_F2_FMT_2_4: u16 = 4;
pub const SIFT_F2_FMT_2_5: u16 = 5;

pub const SIFT_PAGE_PAYLOAD: usize = 8152;
/// Maximum named fields in a fielded text index.
pub const SIFT_MAX_FIELDS: usize = 14;
pub const SIFT_GRANULE_ROWS: usize = 8192;
pub const SIFT_DV_MASK_WORDS: usize = SIFT_GRANULE_ROWS / 64;
pub const SIFT_OFFMASK_WORDS: usize = 8;

pub const SIFT_KEY_ORDER_MAX: usize = 8;
pub const SIFT_KEY_DESC: u32 = 1;
pub const SIFT_KEY_NULLS_FIRST: u32 = 2;
pub const SIFT_BOUND_COMPS: usize = 3;
pub const SIFT_BOUND_PAYLOAD: usize = 38;
pub const SIFT_BOUND_BYTES: usize = 40;

pub const SIFT_CC_ALG_NONE: u8 = 0;
pub const SIFT_CC_ALG_LZ4: u8 = 1;
pub const SIFT_CC_ALG_ZSTD: u8 = 2;

pub const SIFT_SEG_IMMUTABLE: u8 = 1;

pub const SIFT_PART_EXT_REMOTE: u8 = 1 << 0;
pub const SIFT_PART_EXT_KEY_MARKS: u8 = 1 << 1;
pub const SIFT_PART_EXT_COL_STATS: u8 = 1 << 2;
pub const SIFT_PART_EXT_EXPIRED: u8 = 1 << 3;
pub const SIFT_PART_EXT_SLAB: u8 = 1 << 4;
pub const SIFT_PART_EXT_PREAGG: u8 = 1 << 5;
pub const SIFT_PART_EXT_TID_HASH: u8 = 1 << 6;
pub const SIFT_PART_EXT_ROW_PACK: u8 = 1 << 7;

pub const SIFT_PART_FLAG_UNFROZEN: u32 = 1 << 0;
pub const SIFT_PART_FLAG_SCOPE: u32 = 1 << 1;
pub const SIFT_PART_FLAG_UNKEYED: u32 = 1 << 3;
pub const SIFT_PART_FLAG_L0_MICRO: u32 = 1 << 4;
pub const SIFT_PART_FLAG_BUILT: u32 = SIFT_PART_FLAG_L0_MICRO;
pub const SIFT_PART_FLAG_TIME_HOT: u32 = 1 << 5;
pub const SIFT_PART_FLAG_TIME_COLD: u32 = 1 << 6;
pub const SIFT_PART_FLAG_HAS_TIME0: u32 = 1 << 7;
pub const SIFT_PART_FLAG_HAS_TIME1: u32 = 1 << 8;
pub const SIFT_PART_FLAG_ALL_VISIBLE: u32 = 1 << 9;
pub const SIFT_PART_FLAG_DV_SETTLED: u32 = 1 << 10;
pub const SIFT_PART_FLAG_PACKED_SLOT: u32 = 1 << 11;
pub const SIFT_PART_FLAG_INLINE_STREAM: u32 = 1 << 16;

pub const SIFT_PDIM_INT64: u8 = 1;
pub const SIFT_PDIM_DICT32: u8 = 2;
pub const SIFT_PDIM_NULLFLAG: u8 = 3;
pub const SIFT_PDIM_IMAGE32: u8 = 19;

pub const SIFT_PCUBE_NULL_GROUPS: u8 = 1 << 0;
pub const SIFT_PCUBE_ELEMENTS: u8 = 1 << 1;
pub const SIFT_PCUBE_LIST: u8 = 1 << 2;
pub const SIFT_PCUBE_PER_FACT: u8 = 1 << 3;
pub const SIFT_PCUBE_ELEM_ENUM: u8 = 1 << 4;
pub const SIFT_PCUBE_ELEM_ENUM_NN: u8 = 1 << 5;
pub const SIFT_PCUBE_ROLLUP_ELIDED: u8 = 1 << 6;
pub const SIFT_PCUBE_KIND: u8 = SIFT_PCUBE_ELEMENTS | SIFT_PCUBE_LIST;

pub const SIFT_ZONE_NONE: u32 = 1 << 0;
pub const SIFT_ZONE_KEY_ALL_ABSENT: u32 = 1 << 1;
pub const SIFT_ZONE_KEY_ALL_PRESENT: u32 = 1 << 2;
pub const SIFT_ZONE_PROMO: u32 = 1 << 3;
pub const SIFT_ZONE_PROMO_EXC: u32 = 1 << 4;
pub const SIFT_ZONE_FLOAT: u32 = 1 << 5;
pub const SIFT_ZONE_HAS_NAN: u32 = 1 << 6;
pub const SIFT_ZONE_KEY_EXACT: u32 = 1 << 7;
pub const SIFT_ZONE_ALL_INT_EXACT: u32 = 1 << 24;
