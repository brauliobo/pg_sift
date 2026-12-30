//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-agg-plan` (`#![forbid(unsafe_code)]`).

pub const SIFT_NHYBE: usize = 8;

pub const SIFT_HYB_HOST_TABLE: u32 = 1;

pub const SIFT_HYB_OR: u32 = 4;

pub const HC_VAR: u8 = 0;

pub const HC_CTID: u8 = 1;

pub const HC_SCORE: u8 = 2;

/// C-ABI mirror of `SiftHybridStats` (`src/agg/planning.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftHybridStats {
    pub dir: u32,
    pub host: u32,
    pub chunks: u64,
    pub bridge_tids: u64,
    pub pages_exact: u64,
    pub pages_lossy: u64,
    pub granules_seen: u64,
    pub granules_skipped: u64,
    pub granules_empty: u64,
    pub granules_all: u64,
    pub granules_sparse_sel: u64,
    pub granules_sparse_excl: u64,
    pub granules_dense: u64,
    pub rows_probed: u64,
    pub rows_emitted: u64,
    pub bridge_rejects: u64,
    pub lossy_rechecks: u64,
    pub zero_heap_rows: u64,
    pub heap_verifies: u64,
    pub peak_bytes: usize,
    pub point: bool,
    pub empty: bool,
}

/// C-ABI mirror of `SiftHybridScan` (`src/core/store/ops.h`).
/// C-ABI mirror of `SiftAggFoldCol` (`src/agg/engine.h`).
#[derive(Copy, Clone, Debug, Default)]
pub struct HybridCol {
    pub kind: u8,
    pub attno: i32,
    pub typid: u32,
    pub scale: i32,
    pub leaf: i32,
}
