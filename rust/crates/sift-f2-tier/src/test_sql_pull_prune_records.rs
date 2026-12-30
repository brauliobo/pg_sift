//! Pure-Rust data records and constants extracted from `sift-pg-f2-storage-maint` (`#![forbid(unsafe_code)]`).

pub const TP_MAX: usize = 8;

pub const COL_CMP_NE: i32 = 2;

pub const COLK_GROUP: u8 = 2;

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct CF2tPullStats {
    pub partitions_skipped: i64,
    pub parts_skipped: i64,
    pub granules_key_skipped: i64,
    pub _granules_router_skipped: i64,
    pub _cache: [u64; 8],
    pub granules_zone_skipped: i64,
    pub _granules_dict_skipped: i64,
    pub _granules_bloom_skipped: i64,
    pub _granules_skip_skipped: i64,
    pub granules_elem_skipped: i64,
    pub _granules_elem_dict_skipped: i64,
    pub granules_elem_elided: i64,
    pub granules_read: i64,
    pub child_chunks: i64,
    pub _child_streams_skipped: i64,
    pub child_dict_granules: i64,
    pub _child_dict_sparse: i64,
    pub child_str_granules: i64,
    pub _dirty_rows: i64,
    pub _aio_batches: i64,
    pub _aio_blocks: i64,
}

#[derive(Debug, Copy, Clone, Default)]
pub struct TestPred {
    pub slot: usize,
    pub op: i32,
    pub val: i64,
}
