//! `SEC_ROW_PACK` (`RPK2` v1 & v2) wire headers and constants (`src/table/f2/row/pack.h`).

use core::mem::{offset_of, size_of};

/// Magic word of `SEC_ROW_PACK` (`"RPK2"`).
pub const SIFT_ROW_PACK_MAGIC: u32 = 0x5250_4B32;
pub const SIFT_ROW_PACK_VER_1: u16 = 1;
pub const SIFT_ROW_PACK_VER: u16 = 2;
pub const SIFT_ROW_PACK_ROWS: usize = 64;
pub const SIFT_ROW_PACK_INLINE_MAX: usize = 128;
pub const SIFT_ROW_PACK_EXT_SENTINEL: u16 = 0xFFFF;
pub const SIFT_ROW_PACK_SHARE_PERCENT: u64 = 40;
pub const SIFT_ROW_PACK_SAMPLE_BLOCKS: usize = 4;

pub const SIFT_RPACK_CODEC_RAW: u16 = 0;
pub const SIFT_RPACK_CODEC_LZ4: u16 = 1;
pub const SIFT_RPACK_CODEC_MASK: u16 = 0xF;

pub const SIFT_RPACK_FLAG_NONE: u16 = 0;
pub const SIFT_RPACK_FLAG_HAS_WIDE: u16 = 1 << 0;

/// 32-byte `SiftRowPackHdr` wire header.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftRowPackHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub ncols: u16,
    pub rows_per_blk: u16,
    pub nblocks: u32,
    pub nrows: u32,
    pub dir_off: u32,
    pub data_off: u64,
}

const _: () = assert!(size_of::<SiftRowPackHdr>() == 32);
const _: () = assert!(offset_of!(SiftRowPackHdr, nblocks) == 12);
const _: () = assert!(offset_of!(SiftRowPackHdr, data_off) == 24);

/// 16-byte `SiftRowPackBlockEntry` (v1 directory entry & v2 base).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftRowPackBlockEntry {
    pub off_qwords: u32,
    pub comp_len: u32,
    pub raw_len: u32,
    pub nrows: u16,
    pub codec_flags: u16,
}

const _: () = assert!(size_of::<SiftRowPackBlockEntry>() == 16);
const _: () = assert!(offset_of!(SiftRowPackBlockEntry, raw_len) == 8);
const _: () = assert!(offset_of!(SiftRowPackBlockEntry, codec_flags) == 14);

/// 20-byte `SiftRowPackBlockEntryV2` (v2 directory entry with CRC32C).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftRowPackBlockEntryV2 {
    pub base: SiftRowPackBlockEntry,
    pub crc32c: u32,
}

const _: () = assert!(size_of::<SiftRowPackBlockEntryV2>() == 20);

/// 16-byte `SiftRowPackCol` column descriptor.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftRowPackCol {
    pub kind: u8,
    pub width: u8,
    pub pad16: u16,
    pub pad32: u32,
    pub base: i64,
}

const _: () = assert!(size_of::<SiftRowPackCol>() == 16);
