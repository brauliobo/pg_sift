//! Format 2.5 Bit-58 (`SIFT_F25_COL_LINEAGE_DIGEST`) 128-bit per-column content
//! digests, rewritten-granule lineage matching (`digest.c`), and `CLNG` compaction
//! lineage wire codecs (`lineage.{h,c}`).

// ---------------------------------------------------------------------------
// `CLNG` Wire Structures (`lineage.h`)
// ---------------------------------------------------------------------------

pub(crate) const SIFT_COMPACT_LINEAGE_MAGIC: u32 = 0x474E_4C43; // "CLNG"
pub(crate) const SIFT_COMPACT_LINEAGE_VERSION: u16 = 1;
pub(crate) const SIFT_COMPACT_LINEAGE_DICT_CAP: u64 = 2u64 << 20;

pub const SIFT_CLNG_WHOLE_PARTS: u32 = 1u32 << 0;
pub const SIFT_CLNG_GRANULE_MAP: u32 = 1u32 << 1;
pub const SIFT_CLNG_GRANULE_CONCAT: u32 = 1u32 << 2;
pub const SIFT_CLNG_DICT_IDENTITY: u32 = 1u32 << 3;
pub const SIFT_CLNG_DICT_REMAPPED: u32 = 1u32 << 4;
pub(crate) const SIFT_CLNG_DELTA_FOLDED: u32 = 1u32 << 5;
pub(crate) const SIFT_CLNG_DV_EXCISED: u32 = 1u32 << 6;

pub(crate) const SIFT_CLNG_SRC_FOLDED: u32 = 1u32 << 0;
pub const SIFT_CLNG_SRC_DICT_IDENTITY: u32 = 1u32 << 1;

pub const SIFT_CLNG_GRAN_EXACT: u32 = 1u32 << 0;
pub(crate) const SIFT_CLNG_GRAN_DV_EXCISED: u32 = 1u32 << 1;
pub const SIFT_CLNG_GRAN_FOLDED: u32 = 1u32 << 2;
pub(crate) const SIFT_CLNG_GRAN_COL_LINEAGE: u32 = 1u32 << 3;

pub const SIFT_CLNG_DICT_UNMAPPED: u32 = 1u32 << 0;

/// 56-byte compaction lineage header (`SiftCompactLineageHdr`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CompactLineageHdr {
    pub magic: u32,
    pub version: u16,
    pub reserved: u16,
    pub flags: u32,
    pub nsources: u32,
    pub ngranules: u32,
    pub ndicts: u32,
    pub ncodes: u32,
    pub pad: u32,
    pub folded_att_bloom: u64,
    pub folded_delta_gen: u64,
    pub out_nrows: u64,
}

const _: () = assert!(core::mem::size_of::<CompactLineageHdr>() == 56);

/// 40-byte compaction lineage source entry (`SiftCompactLineageSrc`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CompactLineageSrc {
    pub src_gen: u64,
    pub dv_gen: u64,
    pub live_rows: u64,
    pub ndead: u32,
    pub ngranules: u32,
    pub flags: u32,
    pub reserved: u32,
}

const _: () = assert!(core::mem::size_of::<CompactLineageSrc>() == 40);

/// 16-byte per-granule lineage entry (`SiftCompactLineageGran`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CompactLineageGran {
    pub src_idx: u32,
    pub src_granule: u32,
    pub flags: u32,
    pub reserved: u32,
}

const _: () = assert!(core::mem::size_of::<CompactLineageGran>() == 16);

/// 16-byte per-dictionary remap entry (`SiftCompactLineageDict`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CompactLineageDict {
    pub src_idx: u16,
    pub leaf: u16,
    pub ncodes: u32,
    pub off: u32,
    pub flags: u32,
}

const _: () = assert!(core::mem::size_of::<CompactLineageDict>() == 16);

// ---------------------------------------------------------------------------
// Format 2.5 Bit-58 Per-Column 128-bit Content Digests (`digest.c`)
// ---------------------------------------------------------------------------
