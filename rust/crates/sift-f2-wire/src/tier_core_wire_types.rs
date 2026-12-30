//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

pub const SIFT_TIER_E_ARG: i32 = 1;

pub const SIFT_TIER_E_URI: i32 = 2;

pub const SIFT_TIER_E_NO_CURL: i32 = 3;

pub const SIFT_TIER_E_NO_CRED: i32 = 4;

pub const SIFT_TIER_E_IO: i32 = 5;

pub const SIFT_TIER_E_TOO_LARGE: i32 = 9;

/// C-ABI mirror of `SiftTierRawRange` in `src/col/f2/tier/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftTierRawRangeC {
    pub off: u64,
    pub len: u64,
}

/// C-ABI mirror of `SiftTierPlanRange` in `src/col/f2/tier/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftTierPlanRangeC {
    pub off: u64,
    pub len: u64,
    pub useful_bytes: u64,
    pub gap_bytes: u64,
}
