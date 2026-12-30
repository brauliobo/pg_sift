//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-agg` (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `SiftSampleGranule` (`src/agg/ext.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftSampleGranule {
    pub part_idx: u32,
    pub nrows: u16,
    pub pad: u16,
    pub weight: f32,
    pub pad2: u32,
    pub tid_min: u64,
    pub tid_max: u64,
}

/// C-ABI mirror of `SiftPlanCardPart` (`src/col/f2/meta.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftPlanCardPart {
    pub part_gen: u64,
    pub header_blk: u32,
    pub pad: u32,
}
