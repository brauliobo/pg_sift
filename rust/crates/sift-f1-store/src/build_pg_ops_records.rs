//! Pure-Rust data records and constants extracted from `sift-pg-f1` (`#![forbid(unsafe_code)]`).

pub const SIFT_COL_BUILD_RUNS: u64 = 121;

pub const SIFT_COL_SCAN_LEAVES: i32 = 64;

pub const SIFT_SCAN_KINDS: i32 = 2;

pub const SCOPE_ROWS_FACTOR: u64 = 2;

pub const F1_ROWFILE_BLOCK_MIN: usize = 1 << 10;

pub const F1_ROWFILE_BLOCK_MAX: usize = 32 << 10;

pub const SIFT_TEST_PHASE_COL_BUILD_SCAN: i32 = 2;

pub const SIFT_TEST_PHASE_COL_BUILD_WRITE: i32 = 3;

pub const SIFT_TEST_PHASE_COL_TAIL: i32 = 4;

pub const F1_PROGRESS_SUBPHASE: i32 = 10;

pub const F1_PROGRESS_TUPLES_DONE: i32 = 12;

pub const PROGRESS_SCAN_BLOCKS_TOTAL: i32 = 15;

pub const PROGRESS_SCAN_BLOCKS_DONE: i32 = 16;

#[derive(Debug, Copy, Clone)]
pub struct BuildEnvInfo {
    pub maintenance_work_mem: i32,
    pub nbuffers: i32,
    pub min_parallel_table_scan_size: i32,
    pub journal_empty: bool,
    pub col_building: u32,
    pub max_alloc_size: usize,
    pub scan_sum_off: usize,
}
