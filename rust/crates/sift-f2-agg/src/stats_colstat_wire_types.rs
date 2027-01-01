//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-agg` (`#![forbid(unsafe_code)]`).

#[derive(Copy, Clone, Debug, Default)]
pub struct ColstatPartInfo {
    pub part_gen: u64,
    pub nrows: u64,
    pub header_blk: u32,
    pub tid_min: u64,
    pub tid_max: u64,
}
