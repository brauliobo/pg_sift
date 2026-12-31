//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-agg-exec` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftBsStats {
    pub initial_runs: u64,
    pub peak_headers: u64,
    pub fan: u64,
    pub budget: u64,
    pub peak_bytes: u64,
    pub input_buffer: u64,
    pub run_comparisons: u64,
    pub merge_comparisons: u64,
    pub merge_rows: u64,
    pub run_bytes: u64,
    pub written: u64,
    pub read: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct BsEntry {
    pub k0: u64,
    pub off: u64,
    pub len_flags: u32,
    pub pad: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct BsRun {
    pub fileno: c_int,
    pub offset: i64,
    pub nrows: u64,
    pub bytes: u64,
}
sift_abi::record!(BsRun { fileno: c_int, offset: i64, nrows: u64, bytes: u64 });

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct BsRandPos {
    pub idx: u64,
    pub eof: bool,
    pub prev_fileno: c_int,
    pub prev_offset: i64,
    pub last_fileno: c_int,
    pub last_offset: i64,
    pub next_fileno: c_int,
    pub next_offset: i64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct BsFirstKey {
    pub i32_key: bool,
    pub i64_key: bool,
    pub unsigned_key: bool,
    pub reverse: bool,
    pub nulls_first: bool,
    pub abbreviated: bool,
    pub single: bool,
}
