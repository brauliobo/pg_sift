//! Pure-Rust data records and constants extracted from `sift-pg-agg-exec` (`#![forbid(unsafe_code)]`).

pub const ERRCODE_DIVISION_BY_ZERO: i32 = 0x0200_0812;

#[repr(C)]
#[derive(Debug, Copy, Clone, Default)]
pub struct CSiftDuStats {
    pub fused: u64,
    pub converted: u64,
    pub finished: u64,
    pub accepted: u64,
    pub buckets: u64,
    pub largest: u64,
    pub retained: u64,
    pub allocated: u64,
    pub used: u64,
    pub peak: u64,
    pub visits: u64,
    pub probes: u64,
    pub comparisons: u64,
    pub sort_bound: u64,
    pub sorted: u64,
    pub emitted: u64,
}
