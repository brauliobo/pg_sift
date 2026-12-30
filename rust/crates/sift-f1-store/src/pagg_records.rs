//! Pure-Rust data records and constants extracted from `sift-pg-f1` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const SIFT_PAGG_SPEC_DIMS: usize = 32;

pub const SIFT_PAGG_ROLLUP_TUPLES: u32 = 4096;

pub const SIFT_PAGG_ROLLUP_MIN: u32 = 64;

pub const SIFT_PAGG_ROWS_CELLS: u32 = 4096;

pub const SIFT_PAGG_ROWS_RATIO: u32 = 10;

pub const SIFT_CAL_YEAR: i32 = 3;

pub const SIFT_PAGG_DEF_MEAS: usize = 8;

pub const SIFT_PAGG_DEF_GROUPS: u32 = 256;

pub const SIFT_PAGG_CAL_GROUPS: u32 = 1024;

pub const SIFT_PAGG_KEYGROUP_CAL_GROUPS: u32 = 8192;

pub const SIFT_PAGG_CAL_ROWS: u64 = 8;

pub const SIFT_PAGG_CUBE_GROUPS: u32 = 4096;

pub const SIFT_PAGG_DEF_PERMILLE: u32 = 400;

pub const SIFT_PAGG_ROLLUP_PERMILLE: usize = 20;

pub const SIFT_PAGG_EXC_DIV: u32 = 100;

pub const SIFT_PAGG_EXC_SHARE: usize = 2;

pub const SIFT_PAGG_EXC_ROWS: usize = 32;

pub const SIFT_PAGG_MIN_BUDGET: usize = 2048;

pub const SIFT_PAGG_CUBE_MIN_BUDGET: usize = 8192;

pub const SIFT_PAGG_CAL_PERMILLE: usize = 100;

pub const PAGG_NULLGROUP: u8 = 0x01;

pub const PAGG_MINMAX: u8 = 0x02;

pub const PAGG_MEASLEN: u8 = 0x80;

pub const PAGG_MAX_TUPLES: u32 = 4096;

pub const SIFT_CDSETS_LEAVES: c_int = 7;

pub const PAGG_USECS_DAY: i64 = 86_400_000_000;

pub const PAGG_EPOCH_DAYS: i64 = 10_957;

pub const PAGG_TS_DAYS: i64 = 106_751_991;

pub const PAGG_DATE_DAYS: i64 = 2_147_483_000;

pub const DSETS_SPAN: i64 = 1i64 << 22;

/// C-ABI mirror of `SiftCRollupNeed` measure slot.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCRollupNeedMeasC {
    pub leaf: i16,
    pub sums: bool,
    pub minmax: bool,
}
