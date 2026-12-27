//! Zero-pointer `#[repr(C)]` Parallel DSM shared-memory layout & synchronization
//! protocol (`src/agg/par/par.h`, `src/agg/par/dsm.c`, `src/agg/par/plan.c`).
//!
//! Every shared struct placed in DSM contains strictly offsets and atomics (zero raw
//! pointers), with compile-time layout assertions verifying PostgreSQL cache-line
//! isolation (`64B` / `128B`) and `SiftAggRecHdr` / `SiftAggDistRec` wire offsets.

use core::mem::{offset_of, size_of};
use core::sync::atomic::{AtomicU32, AtomicU64};

pub(crate) const PAR_CACHE_LINE: usize = 128;

pub const AGGREC_DIST_FUSED: u16 = 0x0020;

/// Exact 32-byte record header matching C `SiftAggRecHdr` (`hash64` at byte offset 8).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ParRecHdr {
    pub len: u32,
    pub set_idx: u16,
    pub flags: u16,
    pub hash64: u64,
    pub key: [u64; 2],
}

/// Exact 32-byte integer distinct record matching C `SiftAggDistRec` (`hash64` at offset 8, `flags` at offset 6).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ParDistRec {
    pub len: u32,
    pub plen: u16,
    pub flags: u16,
    pub hash64: u64,
    pub value: i64,
    pub slot: u16,
    pub pad: u16,
    pub pad2: u32,
}

const _: () = {
    assert!(size_of::<ParRecHdr>() == 32);
    assert!(offset_of!(ParRecHdr, hash64) == 8);
    assert!(offset_of!(ParRecHdr, flags) == 6);
    assert!(size_of::<ParDistRec>().is_multiple_of(8));
    assert!(offset_of!(ParDistRec, hash64) == offset_of!(ParRecHdr, hash64));
    assert!(offset_of!(ParDistRec, flags) == offset_of!(ParRecHdr, flags));
};

/// Per-worker cache-line-isolated counters matching `SiftAggParWorkerStats` (512 bytes, 8-byte aligned).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ParWorkerStats {
    pub morsels_stolen: u64,
    pub parts_scanned: u64,
    pub grans_scanned: u64,
    pub grans_pruned_zone: u64,
    pub grans_pruned_bloom: u64,
    pub grans_pruned_skip: u64,
    pub grans_pruned_search: u64,
    pub grans_pruned_tid: u64,
    pub grans_pruned_router: u64,
    pub l0_slabs_read: u64,
    pub bytes_compressed: u64,
    pub bytes_decoded: u64,
    pub cache_hits: [u64; 4],
    pub cache_misses: [u64; 4],
    pub coverage_direct: u64,
    pub coverage_parts: u64,
    pub coverage_granules: u64,
    pub coverage_residual: u64,
    pub grans_preagg: u64,
    pub grans_preagg_delta: u64,
    pub grans_preagg_super: u64,
    pub grans_preagg_net: u64,
    pub grans_except_read: u64,
    pub point_rows: u64,
    pub grans_pruned_dict: u64,
    pub cfilt_grans_total: u64,
    pub cfilt_grans_hit: u64,
    pub rows_scanned: u64,
    pub heap_reread_rows: u64,
    pub heap_vet_rows: u64,
    pub log_vet_rows: u64,
    pub heap_rows_dead: u64,
    pub heap_vet_blocks: u64,
    pub heap_vet_why: [u64; 6],
    pub aio_batches: u64,
    pub aio_blocks: u64,
    pub groups_emitted: u64,
    pub radix_parts_claimed: u64,
    pub radix_parts_spilled: u64,
    pub spill_bytes: u64,
    pub peak_mem_bytes: u64,
    pub topk_dropped: u64,
    pub workers: u64,
    pub dirty_rows: u64,
    pub pad: [u64; 9],
}

const _: () = {
    assert!(size_of::<ParWorkerStats>() == 512);
    assert!(size_of::<ParWorkerStats>().is_multiple_of(PAR_CACHE_LINE));
};

/// Cache-line-isolated atomic counter wrapper used inside [`ParDsmHdr`].
#[repr(C, align(128))]
#[derive(Debug, Default)]
pub(crate) struct CacheAlignedAtomicU32 {
    pub val: AtomicU32,
}

/// Cache-line-isolated opaque PostgreSQL `Barrier` slot inside [`ParDsmHdr`].
#[repr(C, align(128))]
#[derive(Debug)]
pub(crate) struct CacheAlignedBarrier {
    pub raw: [u8; 36],
}

impl Default for CacheAlignedBarrier {
    fn default() -> Self {
        Self { raw: [0u8; 36] }
    }
}

/// Cache-line-isolated opaque `SiftParMemBudget` slot inside [`ParDsmHdr`].
#[repr(C, align(128))]
#[derive(Debug)]
pub(crate) struct ParMemBudget {
    pub raw: [u8; 128],
}

impl Default for ParMemBudget {
    fn default() -> Self {
        Self { raw: [0u8; 128] }
    }
}

/// Cache-line-isolated partial ring counters matching `SiftParPartialRing`.
#[repr(C, align(128))]
#[derive(Debug, Default)]
pub(crate) struct ParPartialRing {
    pub total_recs: AtomicU64,
    pub total_bytes: AtomicU64,
    pub max_chunks: u32,
    pub _pad: u32,
}

const _: () = {
    assert!(size_of::<CacheAlignedAtomicU32>() == PAR_CACHE_LINE);
    assert!(size_of::<CacheAlignedBarrier>() == PAR_CACHE_LINE);
    assert!(size_of::<ParMemBudget>() == PAR_CACHE_LINE);
    assert!(size_of::<ParPartialRing>() == PAR_CACHE_LINE);
};

/// Zero-pointer `#[repr(C, align(128))]` DSM header matching `SiftAggParDsmHdr`.
///
/// All section locations are relative byte offsets from the start of the DSM chunk;
/// zero raw pointers exist anywhere in this structure.
#[repr(C, align(128))]
#[derive(Debug)]
pub(crate) struct ParDsmHdr {
    pub magic: u32,
    pub strategy: u16,
    pub nworkers_planned: u16,
    pub n_parts: u32,
    pub n_staged_dead: u32,
    pub n_aggs: u32,
    pub n_dist: u32,
    pub radix_nparts: u32,
    pub radix_max_chunks: u32,
    pub rescan_gen: u32,
    pub seg_handle: u32,
    pub plain_slot_bytes: u32,
    pub n_children: u32,
    pub streamed: u8,
    pub alone: u8,
    pub _pad0: [u8; 6],

    // Relative byte offsets inside the DSM segment (zero raw pointers).
    pub part_ref_bytes: u64,
    pub parts_off: u64,
    pub staged_dead_off: u64,
    pub morsel_off: u64,
    pub coord_off: u64,
    pub plain_off: u64,
    pub dist_off: u64,
    pub stats_off: u64,
    pub lookup_off: u64,
    pub lookup_bytes: u64,
    pub total_bytes: u64,

    pub phase_barrier: CacheAlignedBarrier,
    pub next_pid: CacheAlignedAtomicU32,
    pub keeper: CacheAlignedAtomicU32,
    pub final_emitter: CacheAlignedAtomicU32,
    pub escalated: CacheAlignedAtomicU32,
    pub overflow_risk: CacheAlignedAtomicU32,
    pub overflow_next_part: CacheAlignedAtomicU32,
    pub aborted: CacheAlignedAtomicU32,
    pub ring: ParPartialRing,
    pub mem_budget: ParMemBudget,
}

const _: () = {
    assert!(size_of::<ParDsmHdr>() == 1536);
};
