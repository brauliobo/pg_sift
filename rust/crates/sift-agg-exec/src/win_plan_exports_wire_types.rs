//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-agg-exec` (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `SiftWinZone` (`src/agg/vec.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftWinZone {
    pub min: i64,
    pub max: i64,
    pub has_null: bool,
    pub all_null: bool,
}

pub use sift_abi::ffi::CSiftTournBound;
