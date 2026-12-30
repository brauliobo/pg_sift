//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-agg-exec` (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `SiftI128` (`src/agg/vec.h`, size 16, align 16).
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftI128Radix {
    pub lo: u64,
    pub hi: i64,
}

/// C-ABI mirror of `SiftStateSum128` (`src/agg/planning.h`, size 32, align 16).
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftStateSum128 {
    pub sum: CSiftI128Radix,
    pub n: i64,
    pub pad: i64,
}

/// C-ABI mirror of `OutRec` (`src/agg/par/radix_test.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CRadixOutRec {
    pub id: u64,
    pub cnt: i64,
    pub sum: i64,
    pub mn: i64,
    pub mx: i64,
    pub s: CSiftStateSum128,
    pub dist: u64,
    pub key_ok: bool,
}
