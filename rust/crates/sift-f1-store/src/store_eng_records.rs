//! Pure-Rust data records and constants extracted from `sift-pg-f1` (`#![forbid(unsafe_code)]`).

pub const F1_SLICE_POINTS: usize = 8;

pub const SIFT_XID_COMMITTED: u32 = 1;

pub const SIFT_XID_OPEN: u32 = 2;

pub const SIFT_XID_ABORTED: u32 = 3;

pub const SIFT_STAT_ROWS_DIRTY: u32 = 6;

pub const STORE_MAINTENANCE_REQUESTS: u32 = 7;

/// C-ABI `SiftCZone` (80 bytes, `src/col/f1/portable.h`).
#[repr(C)]
#[derive(Debug, Copy, Clone, Default)]
pub struct CSiftCZone {
    pub min: i64,
    pub max: i64,
    pub sum_i: i64,
    pub sum_f: f64,
    pub nnull: u32,
    pub nvals: u32,
    pub flags: u32,
    pub pad: u32,
    pub set: [u64; 4],
}
