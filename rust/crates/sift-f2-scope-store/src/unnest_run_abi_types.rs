//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-scope` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

/// C-ABI mirror of `SiftF2PullStats` (`src/col/f2/pull.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CUnPullStats {
    pub partitions_skipped: i64,
    pub parts_skipped: i64,
    pub granules_key_skipped: i64,
    pub granules_router_skipped: i64,
    pub cache: [u64; 8],
    pub granules_zone_skipped: i64,
    pub granules_dict_skipped: i64,
    pub granules_bloom_skipped: i64,
    pub granules_skip_skipped: i64,
    pub granules_elem_skipped: i64,
    pub granules_elem_dict_skipped: i64,
    pub granules_elem_elided: i64,
    pub granules_read: i64,
    pub child_chunks: i64,
    pub child_streams_skipped: i64,
    pub child_dict_granules: i64,
    pub child_dict_sparse: i64,
    pub child_str_granules: i64,
    pub dirty_rows: i64,
    pub aio_batches: i64,
    pub aio_blocks: i64,
}

/// C-ABI mirror of `UnMap` (`src/col/f2/agg/unnest/int.h`, 12 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CUnMap {
    pub group: c_int,
    pub key: c_int,
    pub value: c_int,
}
