//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-agg-exec` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

/// C-ABI mirror of `SiftGpuCostIn` in `src/agg/ext.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGpuCostIn {
    pub mode: u32,
    pub finish: u32,
    pub fast: bool,
    pub rows: f64,
    pub scan_rows: f64,
    pub enc_bytes: f64,
    pub cold_share: f64,
    pub pcie_gbps: f64,
    pub groups: f64,
    pub table_words: f64,
    pub dist_pairs: f64,
    pub ncols: c_int,
    pub nops: c_int,
    pub nkeys: c_int,
    pub naggs: c_int,
    pub njobs: c_int,
    pub parallel_workers: c_int,
}
