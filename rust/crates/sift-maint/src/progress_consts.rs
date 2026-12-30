//! Pure-Rust progress reporting shared-memory constants (`#![forbid(unsafe_code)]`).

pub const PROGRESS_PARTICIPANTS: usize = 5;
pub const PROGRESS_CELLS: usize = 5;
pub const PROGRESS_HISTORY: usize = 31;
pub const PROGRESS_SLOTS: usize = 256;
pub const PROGRESS_DEPTH: usize = 8;
pub const PROGRESS_ATTEMPTS: usize = 3;
pub const PROGRESS_PAGES: u32 = 64;
pub const SIFT_PROGRESS_UNITS: u64 = 4096;
pub const IO_COUNT: usize = 16;
pub const IO_TEMP_BLKS_WRITTEN: usize = 9;
pub const IO_WAL_RECORDS: usize = 10;
pub const IO_WAL_BYTES: usize = 12;
pub const IO_REQUESTS: usize = 13;
pub const IO_PAGES: usize = 14;
pub const PROGRESS_RUNNING: i32 = 1;
pub const PROGRESS_WAITING: i32 = 2;
pub const PROGRESS_SPILLING: i32 = 3;
pub const PROGRESS_COMPLETE: i32 = 4;
pub const PROGRESS_FAILED: i32 = 5;
pub const PROGRESS_SATURATED: i32 = 1;
pub const PROGRESS_UNAVAILABLE: i32 = 2;
pub const PROGRESS_TRUNCATED: i32 = 3;
pub const PROGRESS_OVERFLOW: i32 = 4;
pub const PROGRESS_MISSING: i32 = 5;
pub const PROGRESS_PARTIAL: i32 = 6;
