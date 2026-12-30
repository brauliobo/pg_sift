//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-agg-exec` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

/// C-ABI mirror of `SiftAggBound` in `src/agg/vexpr.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggBound {
    pub slot: c_int,
    pub has_lo: bool,
    pub has_hi: bool,
    pub lo: i64,
    pub hi: i64,
    pub isnull: bool,
}

/// C-ABI mirror of `SiftAggRange` in `src/agg/vexpr.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggRange {
    pub nbounds: c_int,
    pub bound: [CSiftAggBound; 8],
}
