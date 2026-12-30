//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-agg-exec` (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `SiftUuid16` (`src/agg/vec.h`).
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftUuid16 {
    pub hi: u64,
    pub lo: u64,
}

pub const SIFT_HT_GROUP_WIDTH: usize = 16;

pub const SIFT_HT_MAX_LOAD_NUM: u64 = 7;

pub const SIFT_HT_MAX_LOAD_DEN: u64 = 8;

pub const SIFT_HT_EXT_ALIGN: usize = 64;

/// C-ABI mirror of `SiftAggSlot64` (`src/agg/planning.h`).
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggSlot64 {
    pub hash64: u64,
    pub key: [u64; 2],
    pub flags: u32,
    pub ext_idx: u32,
    pub agg_raw: [u8; 32],
}
