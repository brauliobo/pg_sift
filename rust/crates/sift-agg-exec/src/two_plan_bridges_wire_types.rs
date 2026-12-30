//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-agg-exec` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

/// C-ABI mirror of `TwoGenKeyMeta` (`src/agg/two/cost.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTwoGenKeyMeta {
    pub is_generic: bool,
    pub is_text: bool,
    pub typbyval: bool,
    pub avg_width: i32,
}

/// C-ABI mirror of `TwoSummaryMemo` (`src/agg/two/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTwoSummaryMemo {
    pub oid: [u32; 32],
    pub share: [f64; 32],
    pub read_cost: [f64; 32],
    pub n: c_int,
}
