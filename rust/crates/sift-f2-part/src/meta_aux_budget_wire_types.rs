//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

pub const SIFT_AUX_CAP_PERMILLE: u64 = 10;

pub const SIFT_AUX_COMP_CAP_PERMILLE: u64 = 15;

pub const SIFT_AUX_STATS_PERMYRIAD: u64 = 15;

pub const SIFT_AUX_STATS_MIN_ROWS: u32 = 4096;

pub const SIFT_AUX_BLOOM_MIN_NDV: u64 = 65;

pub const SIFT_AUX_TRIGRAM_MIN_AVG: u64 = 12;

/// C-ABI mirror of `SiftAuxBudget` in `src/col/f2/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftAuxBudget {
    pub cap: u64,
    pub rem: u64,
    pub d_total: u64,
    pub d_comp: u64,
    pub nrows: u32,
    pub ng: u32,
    pub level: u32,
}
