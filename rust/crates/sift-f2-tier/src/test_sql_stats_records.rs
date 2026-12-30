//! Pure-Rust data records and constants extracted from `sift-pg-f2-storage-maint` (`#![forbid(unsafe_code)]`).

pub const L0_NEVENTS: usize = 5;

#[derive(Debug)]
#[repr(C)]
pub struct CPlanSnapshotHead {
    pub _locator: [u32; 3],
    pub _pad0: u32,
    pub manifest_version: u64,
}

#[derive(Debug)]
#[repr(C)]
pub struct CPendDelPageHead {
    pub _magic: u32,
    pub _flags: u16,
    pub _nrecs: u16,
    pub _crc32c: u32,
    pub next_blk: u32,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct BuildStats {
    pub ambuild_temp_bytes: i64,
    pub ambuild_temp_files: i64,
    pub partitions: i32,
    pub parts_written: i32,
    pub workers_launched: i32,
    pub peak_stage_bytes: i64,
    pub spilled_slices: i64,
    pub buf_file_seeks: i64,
    pub chunks_encoded: i64,
    pub chunks_decoded: i64,
    pub evictions: i64,
    pub reduce_passes: i64,
    pub sample_monotonic: bool,
    pub first_claim: i32,
    pub unique_stats: [i64; 4],
}

#[derive(Copy, Clone, Debug, Default)]
pub struct CompactTotals {
    pub calls: i64,
    pub join_calls: i64,
    pub rewrite_calls: i64,
    pub deferred: i64,
    pub granules_copied: i64,
    pub granules_written: i64,
    pub rows_in: i64,
    pub rows_out: i64,
    pub dead_dropped: i64,
    pub frozen: i64,
    pub bytes_out: i64,
    pub dict_cols_remapped: i64,
    pub pack_parts_packed: i64,
    pub pack_pages_freed: i64,
}
