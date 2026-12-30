//! Pure-Rust data records and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

pub const SIFT_SPARSE_VACUUM_BLOCKS: usize = 250_000;

pub const SIFT_SPARSE_DIRTY_SHARE: usize = 16;

pub const SIFT_SPARSE_HASH_BATCH: usize = 16_384;

pub const SIFT_SPARSE_SLOT_WINDOW: usize = 16 << 20;

pub const SIFT_SPARSE_DENSITY_WARMUP: usize = 32;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTidHashHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub log2_buckets: u32,
    pub nrows: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTidHashSlotV2 {
    pub row_idx: u32,
    pub fp16: u16,
    pub granule_id: u16,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTidHashSlotV3 {
    pub row_idx: u32,
    pub granule_id: u32,
    pub fp16: u16,
    pub pad: u16,
}
