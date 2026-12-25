//! Part container wire headers (`PHD2`, `SFBS`, `SFPK`) matching `src/col/f2/part/format.h`.

// ---------------------------------------------------------------------------
// Part Container Wire Headers (`src/col/f2/part/format.h`)
// ---------------------------------------------------------------------------

pub const SIFT_PARTHDR_MAGIC: u32 = 0x5048_4432; // "PHD2"
pub const SIFT_PARTHDR_VERSION_2_0: u16 = 1;
pub const SIFT_PARTHDR_VERSION_2_1: u16 = 2;
pub const SIFT_PARTHDR_VERSION_2_3: u16 = 3;
pub const SIFT_PARTHDR_VERSION_2_4: u16 = 4;

// Per-part Format 2.1+ feature flags (`SiftPartHeaderData.fmt21_flags`)
pub const SIFT_PART_F21_WIDE: u32 = 1u32 << 0;
pub const SIFT_PART_F21_DYN_JSONB: u32 = 1u32 << 1;
pub const SIFT_PART_F21_COPART_HYBRID: u32 = 1u32 << 2;
pub const SIFT_PART_F21_SEC_COMP: u32 = 1u32 << 3;
pub const SIFT_PART_F24_BLOCKED_SEC: u32 = 1u32 << 4;
pub const SIFT_PART_F24_COMPACT_VERS: u32 = 1u32 << 5;
pub const SIFT_PART_F21_KNOWN_MASK: u32 = SIFT_PART_F21_WIDE
    | SIFT_PART_F21_DYN_JSONB
    | SIFT_PART_F21_COPART_HYBRID
    | SIFT_PART_F21_SEC_COMP
    | SIFT_PART_F24_BLOCKED_SEC
    | SIFT_PART_F24_COMPACT_VERS;

// Part flags (`SiftPartHeaderData.flags` / `SiftPartDesc.flags`)
pub use sift_abi::format::{
    SIFT_PART_FLAG_ALL_VISIBLE, SIFT_PART_FLAG_BUILT, SIFT_PART_FLAG_DV_SETTLED,
    SIFT_PART_FLAG_HAS_TIME0, SIFT_PART_FLAG_HAS_TIME1, SIFT_PART_FLAG_L0_MICRO,
    SIFT_PART_FLAG_PACKED_SLOT, SIFT_PART_FLAG_SCOPE, SIFT_PART_FLAG_TIME_COLD,
    SIFT_PART_FLAG_TIME_HOT, SIFT_PART_FLAG_UNFROZEN, SIFT_PART_FLAG_UNKEYED,
};
pub const SIFT_PART_PACK_SLOT_SHIFT: u32 = 12;
pub const SIFT_PART_PACK_SLOT_MASK: u32 = 0xFu32 << SIFT_PART_PACK_SLOT_SHIFT;
pub use sift_abi::format::SIFT_PART_FLAG_INLINE_STREAM;

pub const SIFT_INLINE_EXTENT_RESERVE: usize = 256;
pub const SIFT_SEC_BLK_MAGIC: u32 = 0x5346_4253; // "SFBS"
pub const SIFT_SEC_BLK_VER: u16 = 1;
pub const SIFT_SEC_BLOCK_SIZE: u32 = 65536;

pub const SIFT_PACKED_MAGIC: u32 = 0x5346_504B; // "SFPK"
pub const SIFT_PACKED_VERSION: u16 = 1;
pub const SIFT_PACKED_MAX_SLOTS: usize = 16;
pub const SIFT_PACKED_SLOT_MAX_BYTES: usize = 2000;
pub const SIFT_PACKED_MIN_BATCH: usize = 2;

/// 24-byte section directory entry (`SiftSecDirEntry` in `src/col/f2/part/format.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftSecDirEntry {
    pub tag: u16,
    pub flags: u16,
    pub crc32c: u32,
    pub off: u64,
    pub len: u64,
}

crate::impl_wire_codec!(
    SiftSecDirEntry,
    size = 24,
    fields = [
        tag: u16 => 0,
        flags: u16 => 2,
        crc32c: u32 => 4,
        off: u64 => 8,
        len: u64 => 16,
    ]
);

/// 104-byte part header (`SiftPartHeaderData` in `src/col/f2/part/format.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftPartHeaderData {
    pub magic: u32,
    pub version: u16,
    pub nsec: u16,
    pub crc32c: u32,
    pub flags: u32,
    pub part_gen: u64,
    pub part_id: u32,
    pub level: u16,
    pub ncols: u16,
    pub nrows: u64,
    pub stream_bytes: u64,
    pub ngranules: u32,
    pub granule_rows: u32,
    pub min_xid: u64,
    pub max_xid: u64,
    pub total_extents: u32,
    pub ninline_extents: u32,
    pub extlist_blk: u32,
    pub inline_meta_off: u32,
    pub inline_meta_len: u32,
    pub secdir_off: u32,
    pub extents_off: u32,
    pub fmt21_flags: u32,
}

crate::impl_wire_codec!(
    SiftPartHeaderData,
    size = 104,
    fields = [
        magic: u32 => 0,
        version: u16 => 4,
        nsec: u16 => 6,
        crc32c: u32 => 8,
        flags: u32 => 12,
        part_gen: u64 => 16,
        part_id: u32 => 24,
        level: u16 => 28,
        ncols: u16 => 30,
        nrows: u64 => 32,
        stream_bytes: u64 => 40,
        ngranules: u32 => 48,
        granule_rows: u32 => 52,
        min_xid: u64 => 56,
        max_xid: u64 => 64,
        total_extents: u32 => 72,
        ninline_extents: u32 => 76,
        extlist_blk: u32 => 80,
        inline_meta_off: u32 => 84,
        inline_meta_len: u32 => 88,
        secdir_off: u32 => 92,
        extents_off: u32 => 96,
        fmt21_flags: u32 => 100,
    ]
);

/// 32-byte blocked section header (`SFBS` v1, `SiftSecBlockHdr`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftSecBlockHdr {
    pub magic: u32,
    pub version: u16,
    pub alg: u16,
    pub block_size: u32,
    pub nblocks: u32,
    pub raw_len: u64,
    pub dir_crc32c: u32,
    pub reserved: u32,
}

crate::impl_wire_codec!(
    SiftSecBlockHdr,
    size = 32,
    fields = [
        magic: u32 => 0,
        version: u16 => 4,
        alg: u16 => 6,
        block_size: u32 => 8,
        nblocks: u32 => 12,
        raw_len: u64 => 16,
        dir_crc32c: u32 => 24,
        reserved: u32 => 28,
    ]
);

/// 24-byte blocked section descriptor (`SiftSecBlockDesc`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftSecBlockDesc {
    pub off: u64,
    pub comp_len: u32,
    pub raw_len: u32,
    pub crc32c: u32,
    pub alg: u16,
    pub flags: u16,
}

crate::impl_wire_codec!(
    SiftSecBlockDesc,
    size = 24,
    fields = [
        off: u64 => 0,
        comp_len: u32 => 8,
        raw_len: u32 => 12,
        crc32c: u32 => 16,
        alg: u16 => 20,
        flags: u16 => 22,
    ]
);

/// 16-byte packed inline part slot (`SiftPackedSlot`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftPackedSlot {
    pub part_gen: u64,
    pub part_id: u32,
    pub off: u16,
    pub len: u16,
}

crate::impl_wire_codec!(
    SiftPackedSlot,
    size = 16,
    fields = [
        part_gen: u64 => 0,
        part_id: u32 => 8,
        off: u16 => 12,
        len: u16 => 14,
    ]
);

/// 272-byte packed part page header (`SFPK` v1, `SiftPackedPageData`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftPackedPageData {
    pub magic: u32,
    pub version: u16,
    pub nslots: u16,
    pub crc32c: u32,
    pub used_end: u16,
    pub reserved: u16,
    pub slots: [SiftPackedSlot; SIFT_PACKED_MAX_SLOTS],
}

crate::impl_wire_codec!(
    SiftPackedPageData,
    size = 272,
    fields = [
        magic: u32 => 0,
        version: u16 => 4,
        nslots: u16 => 6,
        crc32c: u32 => 8,
        used_end: u16 => 12,
        reserved: u16 => 14,
        slots: [SiftPackedSlot; SIFT_PACKED_MAX_SLOTS] => 16,
    ]
);
