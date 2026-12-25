//! Zero-pointer `#[repr(C)]` Parallel DSM shared-memory layout & synchronization
//! protocol (`src/agg/par/par.h`, `src/agg/par/dsm.c`, `src/agg/par/plan.c`).
//!
//! Every shared struct placed in DSM contains strictly offsets and atomics (zero raw
//! pointers), with compile-time layout assertions verifying PostgreSQL cache-line
//! isolation (`64B` / `128B`) and `SiftAggRecHdr` / `SiftAggDistRec` wire offsets.

use core::mem::{offset_of, size_of};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Barrier, Condvar, Mutex};

use sift_host::SiftError;

pub const PAR_DSM_MAGIC: u32 = 0x5336_5041;
pub const PAR_CACHE_LINE: usize = 128;
pub const PAR_SHM_ALIGN: usize = 128;
pub const PAR_TWO_STAGE_MAX_GROUPS: u32 = 65_536;
pub const PAR_TWO_STAGE_MERGE_RATIO: f64 = 0.05;
pub const PAR_MIN_GRANULES_PER_W: u32 = 2;
pub const PAR_RADIX_PARTS: u32 = 64;
pub const PAR_RADIX_PARTS_WIDE: u32 = 256;
pub const PAR_WIDE_WORKERS: usize = 4;
pub const PAR_LOCAL_BYTES: u64 = 32 << 20;

pub const AGGREC_WIDE: u16 = 0x0001;
pub const AGGREC_PLAIN: u16 = 0x0002;
pub const AGGREC_DIST: u16 = 0x0004;
pub const AGGREC_DIST_INT: u16 = 0x0008;
pub const AGGREC_DATUM_KEYS: u16 = 0x0010;
pub const AGGREC_DIST_FUSED: u16 = 0x0020;

/// Parallel aggregation execution strategy (`SiftAggParStrategy`).
#[repr(u16)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum ParStrategy {
    #[default]
    Serial = 0,
    TwoStage = 1,
    RadixGrouped = 2,
    RadixUngroupedDist = 3,
    Rows = 4,
}

impl ParStrategy {
    pub const fn from_u16(v: u16) -> Self {
        match v {
            1 => Self::TwoStage,
            2 => Self::RadixGrouped,
            3 => Self::RadixUngroupedDist,
            4 => Self::Rows,
            _ => Self::Serial,
        }
    }
}

/// Exact 32-byte record header matching C `SiftAggRecHdr` (`hash64` at byte offset 8).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ParRecHdr {
    pub len: u32,
    pub set_idx: u16,
    pub flags: u16,
    pub hash64: u64,
    pub key: [u64; 2],
}

/// Exact 32-byte integer distinct record matching C `SiftAggDistRec` (`hash64` at offset 8, `flags` at offset 6).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ParDistRec {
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
pub struct ParWorkerStats {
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
pub struct CacheAlignedAtomicU32 {
    pub val: AtomicU32,
}

/// Cache-line-isolated opaque PostgreSQL `Barrier` slot inside [`ParDsmHdr`].
#[repr(C, align(128))]
#[derive(Debug)]
pub struct CacheAlignedBarrier {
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
pub struct ParMemBudget {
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
pub struct ParPartialRing {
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
pub struct ParDsmHdr {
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

pub const PAR_NO_OWNER: u32 = u32::MAX;

impl ParDsmHdr {
    pub fn new(shape: &ParShape) -> Self {
        let layout = compute_dsm_layout(shape);
        Self {
            magic: PAR_DSM_MAGIC,
            strategy: shape.strategy as u16,
            nworkers_planned: shape.nworkers.min(u16::MAX as usize) as u16,
            n_parts: shape.n_parts,
            n_staged_dead: 0,
            n_aggs: shape.n_aggs,
            n_dist: shape.n_dist,
            radix_nparts: shape.radix_nparts,
            radix_max_chunks: shape.max_chunks,
            rescan_gen: 0,
            seg_handle: 0,
            plain_slot_bytes: 0,
            n_children: 1,
            streamed: 0,
            alone: 0,
            _pad0: [0; 6],
            part_ref_bytes: 16,
            parts_off: layout.parts_off,
            staged_dead_off: layout.parts_off,
            morsel_off: layout.morsel_off,
            coord_off: layout.coord_off,
            plain_off: layout.plain_off,
            dist_off: layout.dist_off,
            stats_off: layout.stats_off,
            lookup_off: layout.lookup_off,
            lookup_bytes: shape.lookup_bytes as u64,
            total_bytes: layout.total_bytes,
            phase_barrier: CacheAlignedBarrier::default(),
            next_pid: CacheAlignedAtomicU32 {
                val: AtomicU32::new(0),
            },
            keeper: CacheAlignedAtomicU32 {
                val: AtomicU32::new(PAR_NO_OWNER),
            },
            final_emitter: CacheAlignedAtomicU32 {
                val: AtomicU32::new(PAR_NO_OWNER),
            },
            escalated: CacheAlignedAtomicU32 {
                val: AtomicU32::new(0),
            },
            overflow_risk: CacheAlignedAtomicU32 {
                val: AtomicU32::new(0),
            },
            overflow_next_part: CacheAlignedAtomicU32 {
                val: AtomicU32::new(0),
            },
            aborted: CacheAlignedAtomicU32 {
                val: AtomicU32::new(0),
            },
            ring: ParPartialRing {
                total_recs: AtomicU64::new(0),
                total_bytes: AtomicU64::new(0),
                max_chunks: shape.max_chunks,
                _pad: 0,
            },
            mem_budget: ParMemBudget::default(),
        }
    }

    #[inline]
    pub const fn strategy(&self) -> ParStrategy {
        ParStrategy::from_u16(self.strategy)
    }

    #[inline]
    pub fn claim_pid(&self) -> u32 {
        self.next_pid.val.fetch_add(1, Ordering::AcqRel)
    }

    /// Atomically elects the first finisher as the `TwoStage` keeper.
    #[inline]
    pub fn try_claim_keeper(&self, pid: u32) -> bool {
        self.keeper
            .val
            .compare_exchange(PAR_NO_OWNER, pid, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// Atomically elects the single emitter for `RadixUngroupedDist`.
    #[inline]
    pub fn try_claim_final_emitter(&self, pid: u32) -> bool {
        self.final_emitter
            .val
            .compare_exchange(PAR_NO_OWNER, pid, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    #[inline]
    pub fn mark_escalated(&self) {
        self.escalated.val.store(1, Ordering::Release);
    }

    #[inline]
    pub fn is_escalated(&self) -> bool {
        self.escalated.val.load(Ordering::Acquire) != 0
    }

    #[inline]
    pub fn mark_aborted(&self) {
        self.aborted.val.store(1, Ordering::Release);
    }

    #[inline]
    pub fn is_aborted(&self) -> bool {
        self.aborted.val.load(Ordering::Acquire) != 0
    }
}

/// Sizing parameters for laying out a parallel DSM segment (`SiftAggParShape`).
#[derive(Clone, Copy, Debug)]
pub struct ParShape {
    pub strategy: ParStrategy,
    pub nworkers: usize,
    pub n_parts: u32,
    pub n_aggs: u32,
    pub n_dist: u32,
    pub radix_nparts: u32,
    pub max_chunks: u32,
    pub lookup_bytes: usize,
    pub mem_budget: u64,
}

impl ParShape {
    pub fn new(strategy: ParStrategy, nworkers: usize, n_parts: u32, n_aggs: u32) -> Self {
        let radix_nparts = radix_parts_for(strategy, nworkers);
        Self {
            strategy,
            nworkers: nworkers.max(1),
            n_parts,
            n_aggs,
            n_dist: 0,
            radix_nparts,
            max_chunks: 64,
            lookup_bytes: 0,
            mem_budget: PAR_LOCAL_BYTES,
        }
    }
}

/// Computed cache-line-aligned section offsets for [`ParDsmHdr`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParDsmLayout {
    pub parts_off: u64,
    pub morsel_off: u64,
    pub coord_off: u64,
    pub plain_off: u64,
    pub dist_off: u64,
    pub stats_off: u64,
    pub lookup_off: u64,
    pub total_bytes: u64,
}

#[inline]
const fn align_up(v: u64, align: u64) -> u64 {
    (v + (align - 1)) & !(align - 1)
}

/// Computes aligned relative byte offsets for every DSM section.
pub const fn compute_dsm_layout(sh: &ParShape) -> ParDsmLayout {
    let cl = PAR_CACHE_LINE as u64;
    let shm = PAR_SHM_ALIGN as u64;
    let mut off = align_up(size_of::<ParDsmHdr>() as u64, cl);
    let parts_off = off;
    off = align_up(off + (sh.n_parts as u64) * 16, shm);
    let morsel_off = off;
    off = align_up(off + 4096, cl);
    let coord_off = off;
    off = align_up(off + (sh.radix_nparts as u64) * 16 + 128, cl);
    let plain_off = off;
    off = align_up(off + ((sh.nworkers + 1) as u64) * 64, cl);
    let dist_off = off;
    off = align_up(off + (sh.n_dist as u64) * 64, cl);
    let stats_off = off;
    off = align_up(
        off + ((sh.nworkers + 1) as u64) * (size_of::<ParWorkerStats>() as u64),
        cl,
    );
    let lookup_off = off;
    let total_bytes = align_up(off + sh.lookup_bytes as u64, cl);
    ParDsmLayout {
        parts_off,
        morsel_off,
        coord_off,
        plain_off,
        dist_off,
        stats_off,
        lookup_off,
        total_bytes,
    }
}

/// Returns the per-worker group-count cap before `TwoStage` escalates to `RadixGrouped`.
#[inline]
pub const fn two_stage_cap(workers: u32) -> u32 {
    let w = if workers == 0 { 1 } else { workers };
    let div = 262_144u32 / w;
    if div < PAR_TWO_STAGE_MAX_GROUPS {
        div
    } else {
        PAR_TWO_STAGE_MAX_GROUPS
    }
}

/// Chooses the radix partition count (`64` or `256`) for `strategy` and `nworkers`.
#[inline]
pub const fn radix_parts_for(strategy: ParStrategy, nworkers: usize) -> u32 {
    if matches!(
        strategy,
        ParStrategy::RadixGrouped | ParStrategy::RadixUngroupedDist
    ) && nworkers >= PAR_WIDE_WORKERS
    {
        PAR_RADIX_PARTS_WIDE
    } else {
        PAR_RADIX_PARTS
    }
}

/// Planner inputs for parallel strategy selection (`SiftAggParInput`).
#[derive(Clone, Copy, Debug)]
pub struct ParPlanInput {
    pub parallel_scan: bool,
    pub has_rls: bool,
    pub has_distinct: bool,
    pub max_workers: usize,
    pub nkeys: usize,
    pub est_rows: f64,
    pub est_groups: f64,
    pub granules: u32,
    pub is_rows_topn: bool,
}

/// Selects the parallel aggregation strategy and worker count (`sift_agg_par_choose_strategy`).
pub fn choose_strategy(inp: &ParPlanInput) -> (ParStrategy, usize, Option<&'static str>) {
    if !inp.parallel_scan || inp.max_workers == 0 {
        return (ParStrategy::Serial, 0, None);
    }
    if inp.has_rls {
        return (ParStrategy::Serial, 0, Some("row_security"));
    }
    let max_by_gran = (inp.granules / PAR_MIN_GRANULES_PER_W) as usize;
    let workers = inp.max_workers.min(max_by_gran);
    if workers == 0 {
        return (ParStrategy::Serial, 0, Some("too_few_granules"));
    }
    if inp.is_rows_topn {
        return (ParStrategy::Rows, workers, None);
    }
    if inp.nkeys == 0 && inp.has_distinct {
        return (ParStrategy::RadixUngroupedDist, workers, None);
    }
    let cap = f64::from(two_stage_cap(workers as u32));
    if inp.est_groups <= cap
        && inp.est_groups * (workers as f64) <= inp.est_rows * PAR_TWO_STAGE_MERGE_RATIO
    {
        (ParStrategy::TwoStage, workers, None)
    } else {
        (ParStrategy::RadixGrouped, workers, None)
    }
}

/// Safe synchronization abstraction over PG `Barrier` + interrupt checks (Blueprint §2.4).
pub trait ParSync: Send + Sync + core::fmt::Debug {
    /// Arrives at a phase barrier and waits for all live participants.
    /// Returns `Err(SiftError::Canceled)` if any participant aborted/detached.
    fn barrier_wait(&self, phase: u32) -> Result<bool, SiftError>;

    /// Detaches an aborting participant so surviving peers never deadlock on a barrier.
    fn barrier_detach(&self);
}

/// Pure-Rust multi-threaded [`ParSync`] built on a detachable phase barrier for tests.
#[derive(Debug)]
pub struct StdParSync {
    state: Arc<(Mutex<DetachBarrierState>, Condvar)>,
    aborted: Arc<AtomicBool>,
    _fallback_barrier: Arc<Barrier>,
}

#[derive(Debug)]
struct DetachBarrierState {
    live: usize,
    arrived: usize,
    epoch: u64,
}

impl StdParSync {
    pub fn new(participants: usize) -> Self {
        let n = participants.max(1);
        Self {
            state: Arc::new((
                Mutex::new(DetachBarrierState {
                    live: n,
                    arrived: 0,
                    epoch: 0,
                }),
                Condvar::new(),
            )),
            aborted: Arc::new(AtomicBool::new(false)),
            _fallback_barrier: Arc::new(Barrier::new(n)),
        }
    }

    pub fn clone_handle(&self) -> Self {
        Self {
            state: Arc::clone(&self.state),
            aborted: Arc::clone(&self.aborted),
            _fallback_barrier: Arc::clone(&self._fallback_barrier),
        }
    }
}

impl ParSync for StdParSync {
    fn barrier_wait(&self, _phase: u32) -> Result<bool, SiftError> {
        if self.aborted.load(Ordering::Acquire) {
            return Err(SiftError::Canceled);
        }
        let (lock, cvar) = &*self.state;
        let mut st = lock.lock().map_err(|_| SiftError::Invariant {
            msg: "StdParSync barrier lock poisoned".to_owned(),
        })?;
        let my_epoch = st.epoch;
        st.arrived += 1;
        if st.arrived >= st.live {
            st.arrived = 0;
            st.epoch += 1;
            cvar.notify_all();
            return if self.aborted.load(Ordering::Acquire) {
                Err(SiftError::Canceled)
            } else {
                Ok(true)
            };
        }
        while st.epoch == my_epoch && !self.aborted.load(Ordering::Acquire) {
            st = cvar.wait(st).map_err(|_| SiftError::Invariant {
                msg: "StdParSync condvar wait failed".to_owned(),
            })?;
        }
        if self.aborted.load(Ordering::Acquire) {
            Err(SiftError::Canceled)
        } else {
            Ok(false)
        }
    }

    fn barrier_detach(&self) {
        self.aborted.store(true, Ordering::Release);
        let (lock, cvar) = &*self.state;
        if let Ok(mut st) = lock.lock() {
            st.live = st.live.saturating_sub(1);
            st.epoch += 1;
            cvar.notify_all();
        }
    }
}
