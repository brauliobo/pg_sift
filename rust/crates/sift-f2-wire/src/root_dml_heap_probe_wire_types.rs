//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

#[derive(Copy, Clone, Default, Debug)]
pub struct ProbeStatsAccum {
    pub vm_pages_read: u64,
    pub heap_pages_read: u64,
    pub batches: u64,
    pub tids_offered: u64,
    pub tids_vm_skipped: u64,
    pub tids_probed: u64,
    pub dead_found: u64,
    pub vm_cache_overflow_skips: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CProbeStatsOut {
    pub vm_pages_read: i64,
    pub heap_pages_read: i64,
    pub batches: i64,
    pub tids_offered: i64,
    pub tids_vm_skipped: i64,
    pub tids_probed: i64,
    pub dead_found: i64,
    pub vm_cache_overflow_skips: i64,
}
