//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

pub const SIFT_MSTATS_MAGIC: u32 = 0x3254_534D; // "MST2"

pub const SIFT_MSTATS_VERSION: u16 = 1;

pub const SIFT_MSTATS_MCV_MAX: usize = 16;

pub const SIFT_MSTATS_HIST_BINS: usize = 16;

pub const SIFT_MCOL_HAS_NDV: u16 = 1 << 0;

pub const SIFT_MCOL_HAS_MCV: u16 = 1 << 1;

pub const SIFT_MCOL_HAS_HIST: u16 = 1 << 2;

pub const SIFT_MCOL_IS_HASH: u16 = 1 << 3;

pub const SIFT_MCOL_NDV_EXACT: u16 = 1 << 4;

pub const SIFT_MCOL_HIST_REST: u16 = 1 << 5;

/// C-ABI mirror of `SiftMStatsHdr` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftMStatsHdr {
    pub magic: u32,
    pub version: u16,
    pub ncols: u16,
    pub ngranules: u32,
    pub njoints: u16,
    pub flags: u16,
    pub total_rows: u64,
}

/// C-ABI mirror of `SiftMStatsCol` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftMStatsCol {
    pub flags: u16,
    pub n_mcv: u8,
    pub n_hist: u8,
    pub est_ndv: u32,
    pub nonnull_rows: u64,
    pub ndv_off: u32,
    pub mcv_off: u32,
    pub hist_off: u32,
    pub pad: u32,
}

/// C-ABI mirror of `SiftMStatsMcv` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftMStatsMcv {
    pub val_or_hash: u64,
    pub count: u64,
}

/// C-ABI mirror of `SiftMStatsJoint` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftMStatsJoint {
    pub col_a: u16,
    pub col_b: u16,
    pub est_ndv: u32,
    pub ndv_off: u32,
    pub pad: u32,
}
