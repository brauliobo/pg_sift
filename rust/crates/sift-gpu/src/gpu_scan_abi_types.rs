//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-agg-exec` (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `SiftGpuCand` (`src/agg/ext.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftGpuCand {
    pub key: i64,
    pub isnull: bool,
    pub part_id: u32,
    pub part_gen: u64,
    pub granule: u32,
    pub row: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CGpuJobMeta {
    pub mode: u32,
    pub finish: u32,
    pub partial: bool,
    pub nkeys: u32,
    pub naggs: u32,
    pub nops: u32,
    pub npool: u32,
    pub est_groups: u64,
    pub tables: u64,
    pub host_budget: u64,
    pub dense_kmin: [i64; 2],
    pub dense_span: [u32; 2],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CGpuAccSlot {
    pub n: i64,
    pub v0: u64,
    pub v1: i64,
}
