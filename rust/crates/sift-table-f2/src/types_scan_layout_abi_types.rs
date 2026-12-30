//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-table` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CCompactCut {
    pub slot: c_int,
    pub _pad0: c_int,
    pub at: i64,
    pub tier: bool,
    pub _pad1: [u8; 3],
    pub epoch_kind: i32,
    pub epoch_mult: i32,
    pub _pad2: c_int,
    pub time_unit: i64,
}

#[repr(C, align(8))]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDictPredCache {
    pub _pad0: u32,
    pub n_matches: u32,
    pub n_maybe: u32,
    pub _pad1: [u8; 36],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftF2GranCounts {
    pub scanned: u64,
    pub pruned_zone: u64,
    pub pruned_bloom: u64,
    pub pruned_skip: u64,
    pub pruned_dict: u64,
    pub pruned_search: u64,
    pub pruned_tid: u64,
    pub pruned_router: u64,
    pub l0_slabs_read: u64,
    pub bytes_compressed: u64,
    pub bytes_decoded: u64,
    pub cache_hits: [u64; 4],
    pub cache_misses: [u64; 4],
    pub bridge_rows: u64,
    pub point_rows: u64,
    pub aio_batches: u64,
    pub aio_blocks: u64,
    pub dirty_rows: u64,
    pub sparse_decodes: u64,
}
