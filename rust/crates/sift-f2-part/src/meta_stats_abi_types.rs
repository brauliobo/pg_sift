//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

pub const SIFT_COL_STATS_MAGIC: u32 = 0x4154_5343; // "CSTA"

pub const SIFT_COL_STATS_VERSION: u16 = 1;

pub const SIFT_COLSTATS_HAS_NULLS: u32 = 1;

pub const SIFT_COLSTAT_ALL_NULL: u16 = 1 << 0;

pub const SIFT_COLSTAT_NDV_EXACT: u16 = 1 << 1;

pub const SIFT_NDV_REGISTERS: usize = 1024;

/// C-ABI mirror of `SiftColStatsHdr` in `src/col/f2/portable.h` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftColStatsHdr {
    pub magic: u32,
    pub version: u16,
    pub ncols: u16,
    pub ngranules: u32,
    pub flags: u32,
}

/// C-ABI mirror of `SiftPartColStat` in `src/col/f2/portable.h` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPartColStat {
    pub total_bytes: u64,
    pub est_ndv: u32,
    pub dominant_enc: u16,
    pub flags: u16,
    pub chunks: [u32; 5],
    pub pad: u32,
}

/// C-ABI mirror of `SiftNdvSketch` in `src/col/f2/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftNdvSketch {
    pub reg: [u8; SIFT_NDV_REGISTERS],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PredicateShape {
    Equality,
    Range,
    IsNull,
    NotNull,
    Substring,
    Other,
}
