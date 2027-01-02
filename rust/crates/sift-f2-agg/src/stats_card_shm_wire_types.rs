//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-agg` (`#![forbid(unsafe_code)]`).

pub use sift_abi::ffi::CSiftSampleGranule;

/// C-ABI mirror of `SiftPlanCardPart` (`src/col/f2/meta.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftPlanCardPart {
    pub part_gen: u64,
    pub header_blk: u32,
    pub pad: u32,
}
