//! Pure-Rust data records and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const CENSUS_SAMPLE_PARTS: u64 = 16;

pub const SIFT_UX_LINE: usize = 256;

pub const PROGRESS_COMMAND_VACUUM: c_int = 1;

pub const PROGRESS_CREATEIDX_PARTITIONS_TOTAL: c_int = 13;

pub const PROGRESS_CREATEIDX_PARTITIONS_DONE: c_int = 14;

pub const PROGRESS_VACUUM_PHASE: c_int = 0;

pub const PROGRESS_VACUUM_TOTAL_HEAP_BLKS: c_int = 1;

pub const PROGRESS_VACUUM_HEAP_BLKS_SCANNED: c_int = 2;

pub const PROGRESS_VACUUM_NUM_INDEX_VACUUMS: c_int = 4;

pub const PROGRESS_VACUUM_MAX_DEAD_TUPLE_BYTES: c_int = 5;

pub const PROGRESS_VACUUM_DEAD_TUPLE_BYTES: c_int = 6;

pub const PROGRESS_VACUUM_NUM_DEAD_ITEM_IDS: c_int = 7;

pub const PROGRESS_VACUUM_INDEXES_TOTAL: c_int = 8;

pub const PROGRESS_VACUUM_INDEXES_PROCESSED: c_int = 9;

pub const PROGRESS_VACUUM_PHASE_SCAN_HEAP: i64 = 1;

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
