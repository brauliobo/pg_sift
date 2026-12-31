//! Pure-Rust data records and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const CENSUS_SAMPLE_PARTS: u64 = 16;

pub const SIFT_UX_LINE: usize = 256;

pub const PROGRESS_CREATEIDX_PARTITIONS_TOTAL: c_int = 13;

pub const PROGRESS_CREATEIDX_PARTITIONS_DONE: c_int = 14;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2RowTicker {
    pub pending: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2TableTrace {
    pub start: i64,
    pub parts_before: u64,
    pub bytes_before: u64,
}
