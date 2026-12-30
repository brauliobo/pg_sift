//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-agg` (`#![forbid(unsafe_code)]`).

pub const SIFT_COL_SYNOPSIS_MAGIC: u32 = 0x4350_5359;

pub const SIFT_COL_SYNOPSIS_VERSION: u16 = 1;

pub const SIFT_CSYN_HAS_PREAGG: u16 = 1 << 1;

/// C-ABI mirror of `SiftColPlanSynopsisHdr` (`src/col/f2/agg/ffi.h`, 64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftColPlanSynopsisHdr {
    pub magic: u32,
    pub version: u16,
    pub ncols: u16,
    pub njoints: u16,
    pub flags: u16,
    pub crc32c: u32,
    pub manifest_version: u64,
    pub schema_hash: u32,
    pub nfiles: u32,
    pub total_live_rows: u64,
    pub total_granules: u64,
    pub column_bytes: u64,
    pub reserved: u64,
}

/// C-ABI mirror of `SiftColPlanSynopsisCol` (`src/col/f2/agg/ffi.h`, 64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftColPlanSynopsisCol {
    pub flags: u16,
    pub pad0: u16,
    pub ndv_est: f32,
    pub avg_comp_bytes_row: f32,
    pub zone_overlap_ratio: f32,
    pub zone_monotonicity: f32,
    pub null_frac: f32,
    pub key_present_frac: f32,
    pub unheld_frac: f32,
    pub skip_cover: f32,
    pub skip_keys: f32,
    pub mean: f32,
    pub pad1: u32,
    pub min_i64: i64,
    pub max_i64: i64,
}

/// C-ABI mirror of `SiftCardPartition` (`src/agg/ext.h`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftCardPartition {
    pub rows: u64,
    pub lo: i64,
    pub hi: i64,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct CSynMetaInfo {
    pub compat_flags: u64,
    pub format_minor: u16,
    pub manifest_version: u64,
    pub total_rows: u64,
    pub total_dead: u64,
    pub nscopes: u32,
    pub npartitions: u32,
}
