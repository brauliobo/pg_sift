//! Execution statistics and telemetry counters shared across `sift-agg-exec`
//! operators and `EXPLAIN (ANALYZE)` formatting (`src/agg/ffi.h`, `src/agg/engine.h`).

pub(crate) const VET_WHY_COUNT: usize = 5;

/// Cache class counters (`SIFT_CACHE_CLS_COUNT`).
pub(crate) const CACHE_CLS_COUNT: usize = 4;

/// Unified scan and execution statistics accumulated during an operator run.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ScanStats {
    pub parts_scanned: u64,
    pub partitions_pruned: u64,
    pub grans_scanned: u64,
    pub grans_pruned_zone: u64,
    pub grans_pruned_bloom: u64,
    pub grans_pruned_skip: u64,
    pub grans_pruned_tid: u64,
    pub grans_pruned_dict: u64,
    pub l0_slabs_read: u64,
    pub batches_in: u64,
    pub rows_scanned: u64,
    pub rows_filtered: u64,
    pub rows_emitted: u64,
    pub groups_emitted: u64,
    pub heap_vet_rows: u64,
    pub heap_rows_dead: u64,
    pub heap_vet_blocks: u64,
    pub heap_vet_why: [u64; VET_WHY_COUNT],
    pub cache_hits: [u64; CACHE_CLS_COUNT],
    pub cache_misses: [u64; CACHE_CLS_COUNT],
    pub spill_count: u64,
    pub spill_bytes: u64,
    pub peak_mem_bytes: u64,
    pub rescan_count: u64,
    pub expr_batches_eval: u64,
    pub dim_probes: u64,
    pub dim_cache_hits: u64,
    pub dim_cache_misses: u64,
}

impl ScanStats {}
