//! Execution statistics and telemetry counters shared across `sift-agg-exec`
//! operators and `EXPLAIN (ANALYZE)` formatting (`src/agg/stats.h`, `src/agg/engine.h`).

/// Reason a batch required heap visibility vetting (`SiftVetWhy`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum VetWhy {
    #[default]
    None = 0,
    Unsettled = 1,
    L0Slab = 2,
    TidRange = 3,
    FenceBroken = 4,
}

pub const VET_WHY_COUNT: usize = 5;

/// Cache class counters (`SIFT_CACHE_CLS_COUNT`).
pub const CACHE_CLS_COUNT: usize = 4;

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

impl ScanStats {
    /// Accumulates `other` counters into `self` (used when merging arms or parallel workers).
    pub fn merge_from(&mut self, other: &Self) {
        self.parts_scanned = self.parts_scanned.saturating_add(other.parts_scanned);
        self.partitions_pruned = self
            .partitions_pruned
            .saturating_add(other.partitions_pruned);
        self.grans_scanned = self.grans_scanned.saturating_add(other.grans_scanned);
        self.grans_pruned_zone = self
            .grans_pruned_zone
            .saturating_add(other.grans_pruned_zone);
        self.grans_pruned_bloom = self
            .grans_pruned_bloom
            .saturating_add(other.grans_pruned_bloom);
        self.grans_pruned_skip = self
            .grans_pruned_skip
            .saturating_add(other.grans_pruned_skip);
        self.grans_pruned_tid = self.grans_pruned_tid.saturating_add(other.grans_pruned_tid);
        self.grans_pruned_dict = self
            .grans_pruned_dict
            .saturating_add(other.grans_pruned_dict);
        self.l0_slabs_read = self.l0_slabs_read.saturating_add(other.l0_slabs_read);
        self.batches_in = self.batches_in.saturating_add(other.batches_in);
        self.rows_scanned = self.rows_scanned.saturating_add(other.rows_scanned);
        self.rows_filtered = self.rows_filtered.saturating_add(other.rows_filtered);
        self.rows_emitted = self.rows_emitted.saturating_add(other.rows_emitted);
        self.groups_emitted = self.groups_emitted.saturating_add(other.groups_emitted);
        self.heap_vet_rows = self.heap_vet_rows.saturating_add(other.heap_vet_rows);
        self.heap_rows_dead = self.heap_rows_dead.saturating_add(other.heap_rows_dead);
        self.heap_vet_blocks = self.heap_vet_blocks.saturating_add(other.heap_vet_blocks);
        for (dst, &src) in self.heap_vet_why.iter_mut().zip(other.heap_vet_why.iter()) {
            *dst = dst.saturating_add(src);
        }
        for (dst, &src) in self.cache_hits.iter_mut().zip(other.cache_hits.iter()) {
            *dst = dst.saturating_add(src);
        }
        for (dst, &src) in self.cache_misses.iter_mut().zip(other.cache_misses.iter()) {
            *dst = dst.saturating_add(src);
        }
        self.spill_count = self.spill_count.saturating_add(other.spill_count);
        self.spill_bytes = self.spill_bytes.saturating_add(other.spill_bytes);
        self.peak_mem_bytes = self.peak_mem_bytes.max(other.peak_mem_bytes);
        self.rescan_count = self.rescan_count.saturating_add(other.rescan_count);
        self.expr_batches_eval = self
            .expr_batches_eval
            .saturating_add(other.expr_batches_eval);
        self.dim_probes = self.dim_probes.saturating_add(other.dim_probes);
        self.dim_cache_hits = self.dim_cache_hits.saturating_add(other.dim_cache_hits);
        self.dim_cache_misses = self.dim_cache_misses.saturating_add(other.dim_cache_misses);
    }

    pub fn note_vet(&mut self, why: VetWhy, checked: u64, dead: u64, blocks: u64) {
        self.heap_vet_rows = self.heap_vet_rows.saturating_add(checked);
        self.heap_rows_dead = self.heap_rows_dead.saturating_add(dead);
        self.heap_vet_blocks = self.heap_vet_blocks.saturating_add(blocks);
        self.heap_vet_why[why as usize] = self.heap_vet_why[why as usize].saturating_add(checked);
    }
}
