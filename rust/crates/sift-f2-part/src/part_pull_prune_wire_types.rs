//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `SiftF2PullStats` (`src/col/f2/part/ffi.h`, 224 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2PullStats {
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

const _: () = assert!(core::mem::size_of::<CSiftF2PullStats>() == 224);
