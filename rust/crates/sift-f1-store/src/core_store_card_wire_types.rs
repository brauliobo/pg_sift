//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f1` (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `SiftCardMcv` (`src/agg/ext.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCardMcvC {
    pub val_or_hash: u64,
    pub freq: f32,
    pub flags: u32,
}

/// C-ABI mirror of `SiftSampleGranule` (`src/agg/ext.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftSampleGranuleC {
    pub part_idx: u32,
    pub nrows: u16,
    pub pad: u16,
    pub weight: f32,
    pub pad2: u32,
    pub tid_min: u64,
    pub tid_max: u64,
}
