//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-agg-exec` (`#![forbid(unsafe_code)]`).

pub const SIFT_WIN_MAX_OFFSET: i64 = 4096;

pub const SWIN_LAST_VALUE: u32 = 6;

pub const SWIN_NTH_VALUE: u32 = 7;

pub const SWIN_NTILE: u32 = 8;

pub const SWIN_PERCENT_RANK: u32 = 9;

pub const SWIN_CUME_DIST: u32 = 10;

pub const SWIN_MODE_WINDOW: u32 = 0;

pub const SWIN_MODE_DISTINCT_FIRST: u32 = 1;

pub const SWIN_MODE_DISTINCT_LAST: u32 = 2;

/// C-ABI mirror of `SiftWinNum` (size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWinNum {
    pub coef_lo: u64,
    pub coef_hi: i32,
    pub scale: i32,
}

/// C-ABI mirror of `SiftWinStats` (size 56).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWinStats {
    pub rows_in: u64,
    pub rows_looked: u64,
    pub rows_out: u64,
    pub skips: u64,
    pub max_pending: u64,
    pub dict_hits: u64,
    pub dict_entries: u64,
}
