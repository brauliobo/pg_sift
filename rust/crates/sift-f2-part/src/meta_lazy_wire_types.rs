//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

pub const SIFT_LF_SKIP: i32 = 0;

pub const SIFT_LF_SPARSE: i32 = 1;

pub const SIFT_LF_DENSE: i32 = 2;

/// C-ABI mirror of `SiftLfResult` in `src/col/f2/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftLfResult {
    pub mode: i32,
    pub n_active: u32,
    pub filter_bytes: u64,
    pub dense_read: bool,
}

/// C-ABI mirror of `SiftLfStats` in `src/col/f2/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftLfStats {
    pub granules: u64,
    pub skipped: u64,
    pub sparse: u64,
    pub dense: u64,
    pub filter_bytes: u64,
    pub payload_bytes_read: u64,
    pub payload_bytes_saved: u64,
    pub whole_reads: u64,
    pub conjunct_runs: u64,
    pub conjunct_skips: u64,
}
