//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

/// 128-bit integer with 8-byte alignment matching `SiftCI128_a8`.
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftCI128A8 {
    pub lo: u64,
    pub hi: u64,
}

/// C-ABI mirror of `SiftScopeGroupBins`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeGroupBinsC {
    pub bin_n: [u64; 5],
}

/// C-ABI mirror of `SiftScopeDayEntry`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeDayEntryC {
    pub day_id: i32,
    pub slot: u32,
    pub row_count: u64,
    pub time_min: i64,
    pub time_max: i64,
    pub time_nn: u32,
    pub time_min_cnt: u32,
    pub time_max_cnt: u32,
    pub has_time: bool,
}
