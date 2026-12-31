//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-core` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const SIFT_COL_ARRLEN_LANES: usize = 3;

pub const SIFT_COLW_NONE: c_int = 0;

pub const SIFT_COLW_NONNULL: c_int = 2;

pub const SIFT_COLW_SHAPE: c_int = 6;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ItemPointerData {
    pub blk_hi: u16,
    pub blk_lo: u16,
    pub off: u16,
}

/// C-ABI `Interval` (`datatype/timestamp.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PgInterval {
    pub time: i64,
    pub day: i32,
    pub month: i32,
}
