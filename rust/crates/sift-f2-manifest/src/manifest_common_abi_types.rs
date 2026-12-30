//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `SiftFsmSlabTable` header (`src/core/f2/meta.h`, 8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftFsmSlabTableHdr {
    pub nslabs: u32,
    pub chain: u32,
}

/// C-ABI mirror of `SiftTailCoarse` (`src/core/f2/meta.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftTailCoarse {
    pub reusable: u64,
    pub quarantine: u64,
    pub meta_free: u64,
    pub struct_pending: u64,
    pub beyond_hw: u64,
    pub total: u64,
}

pub const SIFT_BLK_SCOPE: u32 = 11;

pub const SIFT_CDENT_FLAG_TAG_BYTE: u8 = 1 << 5;

pub const SIFT_FSM_PAGE_HDR_SIZE: usize = 24;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftFsmPageHdr {
    pub magic: u32,
    pub flags: u16,
    pub size_class: u16,
    pub crc32c: u32,
    pub nentries: u32,
    pub next_blk: u32,
    pub pad: u32,
}
