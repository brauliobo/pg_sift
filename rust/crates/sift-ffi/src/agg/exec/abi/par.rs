//! Exact C-ABI struct mirrors for parallel, window, and Top-N execution (`agg_pwt_ffi`).
//!
//! Layouts are verified automatically against C headers by `scripts/check/rust-abi.py`.

use core::ffi::{c_int, c_void};
use core::sync::atomic::{AtomicU32, AtomicU64};

use sift_abi::HostMemCtx;
pub(crate) use sift_abi::agg::SCMP_EQ;
pub(crate) use sift_abi::col::SIFT_COLTAG_UNKNOWN;
pub(crate) use sift_abi::format::SIFT_GRANULE_ROWS;

use crate::agg::exec::abi::agg::CSiftHugeBytes;
use crate::agg::exec::abi::spec::{CSiftAggScanStats, CSiftAggSpec};
use crate::agg::exec::group::abi::{CSiftAggGroup, CSiftMemTracker};
use crate::agg::exec::group::fast::CSiftInlineKey16;
use crate::agg::exec::scan::stats::CSiftAggParWorkerStats;

use crate::agg::exec::abi::win_topn::CSiftAggScanSrc;

pub(crate) const SIFT_AGG_PAR_DSM_MAGIC: u32 = 0x5336_5041;
pub(crate) const SIFT_PAR_TWO_STAGE_MAX_GROUPS: u32 = 65_536;
pub(crate) const SIFT_PAR_MIN_GRANULES_PER_W: u64 = 2;
pub(crate) const SIFT_PAR_ITEMS_MIN: u64 = 16;
pub(crate) const SIFT_PAR_LOCAL_DIST_MAX: u32 = 65_536;
pub(crate) const SIFT_RADIX_CHUNK_SIZE: usize = 65_536;
pub(crate) const SIFT_RADIX_NO_CHUNK: u32 = u32::MAX;
pub(crate) const SIFT_MIN_RADIX_PARTS: u32 = 4;
pub(crate) use crate::agg::exec::consts::SIFT_MAX_RADIX_PARTS;
pub(crate) use crate::agg::exec::consts::SIFT_RADIX_MAX_WORKERS;
pub(crate) const SIFT_RADIX_PAYLOAD: u32 = (SIFT_RADIX_CHUNK_SIZE - 128) as u32;
pub(crate) const SIFT_PAR_SHM_ALIGN: usize = 256;
pub(crate) const SIFT_DIST_CACHE_SLOTS: usize = 256;
pub(crate) const SIFT_DIST_CACHE_ENTRY_BYTES: usize = 80;
pub(crate) const SIFT_WIN_BATCH_CAP: usize = 256;
pub(crate) const SIFT_TOURN_MAX_KEYS: usize = 4;
pub(crate) use crate::agg::exec::consts::SIFT_TOURN_MAX_K;
pub(crate) const SIFT_AGG_PARAM_ROWS: f64 = 100.0;
pub(crate) const SIFT_AGG_BQ_RELID: i32 = 1;
pub(crate) const SIFT_AGG_IXPR_VATT: i16 = 1 << 13;
pub(crate) const SIFT_AGG_ROWS_ALL: u32 = u32::MAX;
pub(crate) const SIFT_ROWS_MORSELS: u8 = 0x10;
pub(crate) use crate::abi::consts::AGGGEN_INIT;
pub(crate) use crate::agg::exec::consts::AGGGEN_NULL;
pub(crate) use crate::agg::exec::consts::SIFT_TSLOT_INLINE;

pub(crate) const AGGREC_WIDE: u16 = 0x0001;
pub(crate) const AGGREC_PLAIN: u16 = 0x0002;
pub(crate) const AGGREC_DIST: u16 = 0x0004;
pub(crate) const AGGREC_DIST_INT: u16 = 0x0008;
pub(crate) const AGGREC_DATUM_KEYS: u16 = 0x0010;
pub(crate) const AGGREC_DIST_FUSED: u16 = 0x0020;

pub(crate) const SAGG_P_SERIAL: u32 = 0;
pub(crate) const SAGG_P_TWO_STAGE: u32 = 1;
pub(crate) const SAGG_P_RADIX_GROUPED: u32 = 2;
pub(crate) const SAGG_P_RADIX_UNGROUPED_DIST: u32 = 3;
pub(crate) const SAGG_P_ROWS: u32 = 4;

pub(crate) const SAGG_S_NEW: u32 = 0;
pub(crate) const SAGG_S_LOCAL: u32 = 1;
pub(crate) const SAGG_S_PARTS: u32 = 2;
pub(crate) const SAGG_S_DONE: u32 = 3;

pub(crate) const SIFT_BUDGET_WORK_MEM: u32 = 0;
pub(crate) const SIFT_BUDGET_HASH_MEM: u32 = 1;
pub(crate) use crate::agg::exec::consts::AGG_RESET_EXPORT;
pub(crate) use crate::agg::exec::consts::AGG_RESET_RECYCLE;

pub(crate) use crate::agg::exec::consts::SSO_SCAN;
pub(crate) const SIFT_PAR_RING: u32 = 1;
pub(crate) use crate::agg::exec::consts::SIFT_PAR_GROUP_LOW;
pub(crate) use crate::agg::exec::consts::SIFT_PAR_GROUP_TOPK_MAX;
pub(crate) const SIFT_PAR_GROUP_BY_KEY: u8 = 255;
pub(crate) use crate::agg::exec::consts::SIFT_PAR_WORD_AGGS;
pub(crate) use crate::agg::exec::consts::SIFT_TS_LEAVES_MAX;
pub(crate) const SIFT_UN_PAIRS_MAX: u32 = 10_240;

pub(crate) const SAGG_OUT_HEAP: u32 = 0;
pub(crate) const SAGG_OUT_KEY: u32 = 1;
pub(crate) const SAGG_OUT_TOTAL: u32 = 2;
pub(crate) const SAGG_OUT_DIM_HEAP: u32 = 3;

pub(crate) const AGG_REFUSE_NO_SOURCE: i32 = 2;
pub(crate) const AGG_REFUSE_COST: i32 = 11;
pub(crate) const AGG_REFUSE_WINDOW_FIRST: i32 = 14;
pub(crate) const TWO_ARM_STORED: u32 = 2;
pub(crate) use crate::abi::consts::SAGG_J_RANGE_SMALL;

pub(crate) const SIFT_CMP_LT: i32 = 1;
pub(crate) const SIFT_CMP_GT: i32 = 5;

/// Portable node tag codes returned by `sift_pwt_fast(10, ...)`.
pub(crate) const PWT_TAG_VAR: u64 = 1;
pub(crate) const PWT_TAG_CONST: u64 = 2;
pub(crate) const PWT_TAG_PARAM: u64 = 3;
pub(crate) const PWT_TAG_OPEXPR: u64 = 4;
pub(crate) const PWT_TAG_FUNCEXPR: u64 = 5;
pub(crate) const PWT_TAG_NULLTEST: u64 = 6;
pub(crate) const PWT_TAG_SCALARARRAYOP: u64 = 7;
pub(crate) const PWT_TAG_CASEEXPR: u64 = 8;
pub(crate) const PWT_TAG_RELABEL: u64 = 9;
pub(crate) const PWT_TAG_COERCEVIAIO: u64 = 10;
pub(crate) const PWT_TAG_PHV: u64 = 11;
pub(crate) const PWT_TAG_WINDOWFUNC: u64 = 13;
pub(crate) const PWT_TAG_AGGREF: u64 = 14;
pub(crate) const PWT_TAG_CUSTOMPATH: u64 = 15;
pub(crate) const PWT_TAG_SUBQUERYSCANPATH: u64 = 16;
pub(crate) const PWT_TAG_PROJECTIONPATH: u64 = 17;
pub(crate) const PWT_TAG_MEMOIZEPATH: u64 = 18;
pub(crate) const PWT_TAG_LIMITPATH: u64 = 19;
pub(crate) const PWT_TAG_SORTPATH: u64 = 20;
pub(crate) const PWT_TAG_INCSORTPATH: u64 = 21;
pub(crate) const PWT_TAG_GATHERPATH: u64 = 22;
pub(crate) const PWT_TAG_GATHERMERGEPATH: u64 = 23;
pub(crate) const PWT_TAG_NESTPATH: u64 = 24;
pub(crate) const PWT_TAG_INDEXPATH: u64 = 25;

pub(crate) const PG_CMD_SELECT: u64 = 1;
pub(crate) const PG_LIMIT_COUNT: u32 = 0;
pub(crate) const PG_LIMIT_WITH_TIES: u32 = 1;
pub(crate) const PG_RELOPT_BASEREL: u64 = 0;
pub(crate) const PG_RTE_RELATION: u64 = 0;
pub(crate) const PG_RTE_FUNCTION: u64 = 3;
pub(crate) const PG_RTE_CTE: u64 = 6;
pub(crate) const PG_PARAM_EXTERN: u64 = 0;
pub(crate) const PG_COERCE_EXPLICIT_CALL: u64 = 0;
pub(crate) const PG_AGGKIND_NORMAL: u64 = 110;
pub(crate) const PG_FIRST_NORMAL_OID: u32 = 16_384;
pub(crate) const PG_F_INT8_INT4: u32 = 481;
pub(crate) const PG_F_INT8_INT2: u32 = 754;
pub(crate) const PG_F_INT8SMALLER: u32 = 1237;
pub(crate) const PG_F_JSONB_OBJECT_FIELD: u32 = 3478;
pub(crate) const PG_F_JSONB_OBJECT_FIELD_TEXT: u32 = 3214;
pub(crate) const PG_INT2_LT: u32 = 95;
pub(crate) const PG_INT8_LT: u32 = 412;
pub(crate) const PG_UPPERREL_WINDOW: i32 = 3;
pub(crate) const PG_UPPERREL_DISTINCT: i32 = 5;
pub(crate) const PG_UPPERREL_ORDERED: i32 = 6;
pub(crate) const PG_UPPERREL_FINAL: i32 = 7;
pub(crate) const PG_SHM_MQ_SUCCESS: u32 = 0;
pub(crate) const PG_SHM_MQ_DETACHED: u32 = 2;
pub(crate) const PG_WL_LATCH_SET: i32 = 1;
pub(crate) const PG_WL_EXIT_ON_PM_DEATH: i32 = 32;
pub(crate) const PG_O_RDONLY: i32 = 0;
pub(crate) const PG_O_RDWR: i32 = 2;
pub(crate) const PG_SEEK_END: i32 = 2;
pub(crate) use crate::abi::consts::PG_LOG;
pub(crate) const PG_DEBUG1: i32 = 14;
pub(crate) const PG_TC_EQ_OPR: i32 = 1;
pub(crate) const PG_TC_LT_OPR: i32 = 2;
pub(crate) const PG_TC_GT_OPR: i32 = 4;
pub(crate) const PG_TC_CMP_PROC: i32 = 8;
pub(crate) const PG_TC_EQ_OPR_FINFO: i32 = 32;
pub(crate) const PG_TC_CMP_PROC_FINFO: i32 = 64;
pub(crate) const PG_TC_HASH_PROC_FINFO: i32 = 128;

pub(crate) type SiftAggRecPutFn = unsafe extern "C" fn(*mut c_void, *const u8, u32);
pub(crate) type SiftAggRecRoomFn = unsafe extern "C" fn(*mut c_void, u64, u32) -> *mut u8;
pub(crate) type SiftRadixBlockFn = unsafe extern "C" fn(*mut c_void, *const u8, u32);
pub(crate) type SiftRadixConsumeFn = unsafe extern "C" fn(*mut c_void, *const c_void, u32);

/// C-ABI mirror of `SiftAggRecHdr` (`src/agg/par/par.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggRecHdr {
    pub len: u32,
    pub set_idx: u16,
    pub flags: u16,
    pub hash64: u64,
    pub key: CSiftInlineKey16,
}

/// C-ABI mirror of `SiftAggDistRec` (`src/agg/par/par.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggDistRec {
    pub len: u32,
    pub plen: u16,
    pub flags: u16,
    pub hash64: u64,
    pub value: i64,
    pub slot: u16,
    pub pad: u16,
    pub _tail: u32,
}

/// C-ABI mirror of `SiftAggRecSink` (`src/agg/par/par.h`, size 24).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggRecSink {
    pub put: Option<SiftAggRecPutFn>,
    pub room: Option<SiftAggRecRoomFn>,
    pub arg: *mut c_void,
}

/// C-ABI mirror of `SiftParPartialRing` (`src/agg/par/par.h`, size 128, align 128).
#[repr(C, align(128))]
pub struct CSiftParPartialRing {
    pub total_recs: AtomicU64,
    pub total_bytes: AtomicU64,
    pub max_chunks: u32,
    pub pad: u32,
    _tail: [u8; 104],
}

/// C-ABI mirror of `SiftParMemBudget` (`src/core/par/budget.h`, size 128, align 128).
#[repr(C, align(128))]
pub struct CSiftParMemBudget {
    pub total_budget: u64,
    pub active_workers: AtomicU32,
    pub slots: u32,
    pub reserved_bytes: AtomicU64,
    pub leader_bytes: u64,
    pub slot_bytes: u64,
    pub peak_reserved: u64,
    pub generation: u32,
    _tail: [u8; 76],
}

/// C-ABI mirror of `SiftAggParDsmHdr` (`src/agg/par/par.h`, size 1536, align 128).
#[repr(C, align(128))]
pub struct CSiftAggParDsmHdr {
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
    pub streamed: bool,
    pub alone: bool,
    _pad0: [u8; 6],
    pub part_ref_bytes: usize,
    pub parts_off: usize,
    pub staged_dead_off: usize,
    pub morsel_off: usize,
    pub coord_off: usize,
    pub plain_off: usize,
    pub dist_off: usize,
    pub stats_off: usize,
    pub lookup_off: usize,
    pub lookup_bytes: usize,
    pub total_bytes: usize,
    _pad1: [u8; 112],
    pub phase_barrier: [u8; 128],
    pub next_pid: AtomicU32,
    _pad_np: [u8; 124],
    pub keeper: AtomicU32,
    _pad_kp: [u8; 124],
    pub final_emitter: AtomicU32,
    _pad_fe: [u8; 124],
    pub escalated: AtomicU32,
    _pad_es: [u8; 124],
    pub overflow_risk: AtomicU32,
    _pad_or: [u8; 124],
    pub overflow_next_part: AtomicU32,
    _pad_on: [u8; 124],
    pub aborted: AtomicU32,
    _pad_ab: [u8; 124],
    pub ring: CSiftParPartialRing,
    pub mem_budget: CSiftParMemBudget,
}

impl CSiftAggParDsmHdr {
    #[inline]
    pub(crate) unsafe fn coord(&mut self) -> *mut CSiftParCoord {
        // SAFETY: `coord_off` points to `SiftParCoord` inside the DSM block.
        unsafe { (self as *mut Self).cast::<u8>().add(self.coord_off).cast() }
    }
    #[inline]
    pub(crate) unsafe fn morsels(&mut self) -> *mut CSiftMorselQueue {
        // SAFETY: `morsel_off` points to `SiftMorselQueue` inside the DSM block.
        unsafe { (self as *mut Self).cast::<u8>().add(self.morsel_off).cast() }
    }
    #[inline]
    pub(crate) unsafe fn stats(&mut self, pid: i32) -> *mut CSiftAggParWorkerStats {
        // SAFETY: `stats_off` holds an array indexed by `pid`.
        unsafe {
            (self as *mut Self)
                .cast::<u8>()
                .add(self.stats_off)
                .cast::<CSiftAggParWorkerStats>()
                .offset(pid as isize)
        }
    }
    #[inline]
    pub(crate) unsafe fn dist_total(&mut self, s: u32) -> *const AtomicU64 {
        // SAFETY: `dist_off` holds 128-byte-aligned `AtomicU64` entries.
        unsafe {
            (self as *mut Self)
                .cast::<u8>()
                .add(self.dist_off + (s as usize) * 128)
                .cast()
        }
    }
    #[inline]
    pub(crate) unsafe fn staged_starts(&self) -> *mut u64 {
        // SAFETY: `staged_dead_off` points to `uint64` array.
        unsafe {
            (self as *const Self as *mut Self)
                .cast::<u8>()
                .add(self.staged_dead_off)
                .cast()
        }
    }
}

/// C-ABI mirror of `SiftAggParShape` (`src/agg/par/par.h`, size 104).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggParShape {
    pub strategy: u32,
    pub nworkers: c_int,
    pub n_parts: u32,
    pub _pad0: u32,
    pub part_ref_bytes: usize,
    pub n_children: u32,
    pub n_staged_dead: u32,
    pub n_aggs: u32,
    pub n_dist: u32,
    pub granules_total: u32,
    pub max_chunks: u32,
    pub radix_nparts: u32,
    pub plain_slot_bytes: u32,
    pub lookup_bytes: usize,
    pub mem_budget: u64,
    pub prefix_bytes: usize,
    pub leader_bytes: usize,
    pub shared_bytes: usize,
    pub consumers: u32,
    pub _pad1: u32,
}

/// C-ABI mirror of `SiftRadixPart` (`src/agg/par/radix.h`, size 128, align 128).
#[repr(C, align(128))]
pub struct CSiftRadixPart {
    pub head: AtomicU64,
    pub rollover: u8,
    _pad0: [u8; 7],
    pub est_rows: AtomicU64,
    pub spilled: AtomicU32,
    _pad1: [u8; 100],
}

/// C-ABI mirror of `SiftRadixChunk` (`src/agg/par/radix.h`, size 128, align 128).
#[repr(C, align(128))]
pub struct CSiftRadixChunk {
    pub next_chunk: u32,
    pub committed: AtomicU32,
    _pad: [u8; 120],
}

/// C-ABI mirror of `SiftRadixSpillDir` (`src/agg/par/radix.h`, size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftRadixSpillDir {
    pub r#fn: i32,
    pub pad: u32,
    pub off: i64,
}

/// C-ABI mirror of `SiftParCoord` (`src/agg/par/radix.h`, size 37760, align 128).
#[repr(C, align(128))]
pub struct CSiftParCoord {
    pub n_parts: u32,
    pub radix_bits: u8,
    _pad0: [u8; 3],
    pub max_chunks: u32,
    pub local_cap: u32,
    pub rescan_gen: u32,
    pub n_participants: u32,
    pub stage_cap: u32,
    _pad1: u32,
    pub mq_size: usize,
    pub chunk_pool_off: usize,
    pub mq_off: usize,
    pub morsel_off: usize,
    _pad2: [u8; 64],
    pub next_part: AtomicU32,
    _pad_np: [u8; 124],
    pub next_free_chunk: AtomicU32,
    _pad_nfc: [u8; 124],
    pub phase_barrier: [u8; 128],
    pub total_rows_scanned: AtomicU64,
    _pad_trs: [u8; 120],
    pub total_groups_out: AtomicU64,
    _pad_tgo: [u8; 120],
    pub spill_files: [u8; 128],
    pub parts: [CSiftRadixPart; SIFT_MAX_RADIX_PARTS],
    pub spill_dir: [CSiftRadixSpillDir; SIFT_RADIX_MAX_WORKERS],
}

/// C-ABI mirror of `SiftMorsel` (`src/core/par/morsel.h`, size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftMorsel {
    pub part: u32,
    pub first: u32,
    pub n: u32,
    pub stolen: bool,
    _pad: [u8; 3],
}

/// C-ABI mirror of `SiftMorselQueue` prefix (`src/core/par/morsel.h`, align 256).
#[repr(C, align(256))]
pub struct CSiftMorselQueue {
    pub total: u32,
    pub n_parts: u32,
    pub n_participants: u32,
    pub n_lanes: u32,
    pub active_mask: AtomicU32,
    pub steal_hint: AtomicU32,
    _pad0: [u8; 104],
    pub lanes: [[u8; 128]; 32],
    _pad1: [u8; 128],
    pub topn_theta: AtomicU64,
    pub part_start: [u32; 0],
}

/// C-ABI mirror of `SiftMorselLanePlan` (`src/core/par/morsel.h`, size 168).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftMorselLanePlan {
    pub n_lanes: u32,
    pub total: u32,
    pub total_work: u64,
    pub cum_g: u32,
    pub _pad: u32,
    pub cum_w: u64,
    pub next_lane: u32,
    pub ends: [u32; 32],
    pub _pad2: u32,
}

/// C-ABI mirror of `SiftParPartHdr` (`src/core/scan_types.h`, size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftParPartHdr {
    pub ngranules: u32,
    pub flags: u16,
    pub child_idx: u16,
    pub est_work: u64,
}

/// C-ABI mirror of `SiftParPlan` (`src/core/scan_types.h`, size 56).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParPlan {
    pub refs: *mut c_void,
    pub ref_bytes: usize,
    pub nrefs: u32,
    pub _pad0: u32,
    pub staged_dead: *mut u64,
    pub nstaged: u32,
    pub _pad1: u32,
    pub cdview: *mut c_void,
    pub cdview_bytes: u32,
}

/// C-ABI mirror of `SiftAggParEngine` (`src/agg/par/par.h`, size 168).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftAggParEngine {
    pub env: *mut c_void,
    pub local_new: Option<unsafe extern "C" fn(*mut c_void, bool) -> *mut c_void>,
    pub scan_new: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
    pub local_free: Option<unsafe extern "C" fn(*mut c_void)>,
    pub scan_hook: Option<
        unsafe extern "C" fn(
            *mut c_void,
            Option<unsafe extern "C" fn(*mut c_void)>,
            Option<SiftAggRecPutFn>,
            *mut c_void,
        ),
    >,
    pub scan_morsel:
        Option<unsafe extern "C" fn(*mut c_void, *const CSiftMorsel, *mut CSiftAggParWorkerStats)>,
    pub scan_unmatched: Option<unsafe extern "C" fn(*mut c_void)>,
    pub local_load: Option<unsafe extern "C" fn(*const c_void) -> u64>,
    pub local_groups: Option<unsafe extern "C" fn(*const c_void) -> u64>,
    pub local_export: Option<unsafe extern "C" fn(*mut c_void, *const CSiftAggRecSink)>,
    pub local_merge: Option<unsafe extern "C" fn(*mut c_void, *const u8)>,
    pub local_merge_block: Option<unsafe extern "C" fn(*mut c_void, *const u8, u32)>,
    pub local_bound: Option<unsafe extern "C" fn(*mut c_void)>,
    pub local_presize: Option<unsafe extern "C" fn(*mut c_void, u64)>,
    pub local_finish: Option<unsafe extern "C" fn(*mut c_void)>,
    pub local_next: Option<unsafe extern "C" fn(*mut c_void, *mut u64, *mut bool) -> bool>,
    pub local_offer: Option<unsafe extern "C" fn(*mut c_void, *mut c_void)>,
    pub local_dist_count: Option<unsafe extern "C" fn(*const c_void, u32) -> u64>,
    pub local_set_dist: Option<unsafe extern "C" fn(*mut c_void, u32, u64)>,
    pub local_take_sums: Option<unsafe extern "C" fn(*mut c_void, *const c_void)>,
    pub local_reset: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
}

/// C-ABI mirror of `SiftExecDictStats` (`src/col/dict_stats.h`, size 48).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftExecDictStats {
    pub code_u32_decodes: u64,
    pub code_i64_temps: u64,
    pub str_view_allocs: u64,
    pub group_batches: u64,
    pub dist_batches: u64,
    pub shared_batches: u64,
}

/// C-ABI mirror of `SiftAggParRun` (`src/agg/par/par.h`).
#[repr(C)]
pub struct CSiftAggParRun {
    pub hdr: *mut CSiftAggParDsmHdr,
    pub coord: *mut CSiftParCoord,
    pub eng: *const CSiftAggParEngine,
    pub topk: *mut c_void,
    pub pid: c_int,
    pub attached: bool,
    pub admitted: bool,
    _pad0: [u8; 2],
    pub generation: u32,
    pub stage: u32,
    pub local: *mut c_void,
    pub plocal: *mut c_void,
    pub emitting: bool,
    _pad1: [u8; 7],
    pub rl: *mut c_void,
    pub spill_reader: *mut c_void,
    pub parts_seen: u32,
    _pad2: u32,
    pub stats: CSiftAggParWorkerStats,
    pub ring_recs: u64,
    pub ring_bytes: u64,
    pub export_cap: u64,
    pub tick: u32,
    _pad3: u32,
    #[cfg(feature = "testing")]
    pub dict_stats0: CSiftExecDictStats,
}

/// C-ABI mirror of `SiftAggParOwner` (`src/agg/par/pg.h`, size 40).
#[repr(C)]
pub struct CSiftAggParOwner {
    pub grant: [u8; 32],
    pub launch: *mut c_void,
}

/// C-ABI mirror of `MemoryContextCallback` (size 24).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CMemoryContextCallback {
    pub func: Option<unsafe extern "C" fn(*mut c_void)>,
    pub arg: *mut c_void,
    pub next: *mut CMemoryContextCallback,
}

/// C-ABI mirror of `SiftAggParNode` (`src/agg/par/pg.h`, size 1064).
#[repr(C)]
pub struct CSiftAggParNode {
    pub owner: CSiftAggParOwner,
    pub cleanup: CMemoryContextCallback,
    pub spec: *const CSiftAggSpec,
    pub desc: *mut c_void,
    pub base: *const CSiftAggScanSrc,
    pub sources: *mut CSiftAggScanSrc,
    pub nsources: c_int,
    _pad0: u32,
    pub star: *mut c_void,
    pub alone: bool,
    pub force_alone: bool,
    pub lookup_valid: bool,
    _pad1: [u8; 5],
    pub lookup_rows: u64,
    pub snap: *mut c_void,
    pub mcx: *mut HostMemCtx,
    pub tuple_cx: *mut HostMemCtx,
    pub hdr: *mut CSiftAggParDsmHdr,
    pub shape: CSiftAggParShape,
    pub plan_window: usize,
    pub plan: CSiftParPlan,
    pub staged_start: *mut u64,
    pub eng: CSiftAggParEngine,
    pub run: *mut CSiftAggParRun,
    pub run_cx: *mut HostMemCtx,
    pub topk: *mut c_void,
    pub total: CSiftAggParWorkerStats,
    pub ring_recs: u64,
    pub ring_bytes: u64,
    pub radix_parts: u32,
    pub escalated: bool,
    pub have_total: bool,
    _pad2: [u8; 2],
}

/// C-ABI mirror of `ParEnv` (`src/agg/par/fold.h`, size 54752).
#[repr(C)]
pub struct CParEnv {
    pub spec: *const CSiftAggSpec,
    pub part_spec: CSiftAggSpec,
    pub scan_spec: CSiftAggSpec,
    pub cx: *mut HostMemCtx,
    pub scan_cx: *mut HostMemCtx,
    pub desc: *mut c_void,
    pub tuple_cx: *mut HostMemCtx,
    pub hdr: *mut CSiftAggParDsmHdr,
    pub owner: CSiftMemTracker,
    pub scan_mt: CSiftMemTracker,
    pub scan_bytes: usize,
    pub direct_bytes: usize,
    pub sources: *const CSiftAggScanSrc,
    pub star: *mut c_void,
    pub nsources: u32,
    _pad0: u32,
    pub snap: *mut c_void,
    pub scan: *mut *mut c_void,
    pub reader: *mut c_void,
    pub stats: CSiftAggScanStats,
    pub seen: CSiftAggScanStats,
    pub op: *mut u32,
    pub cur: *mut CParLocal,
    pub relief: Option<unsafe extern "C" fn(*mut c_void)>,
    pub dist_put: Option<SiftAggRecPutFn>,
    pub relief_arg: *mut c_void,
    pub lean: bool,
    pub has_tail: bool,
    _pad1: [u8; 6],
}

/// C-ABI mirror of `ParLocal` (`src/agg/par/fold.h`, size 144).
#[repr(C)]
pub struct CParLocal {
    pub env: *mut CParEnv,
    pub cx: *mut HostMemCtx,
    pub g: *mut CSiftAggGroup,
    pub scanning: bool,
    _pad0: [u8; 7],
    pub growth: u64,
    pub seen: *mut c_void,
    pub rec: *mut u8,
    pub rec_cap: usize,
    pub dist_out: *mut c_void,
    pub dist: *mut c_void,
    pub keys: CSiftHugeBytes,
    pub tail: CSiftHugeBytes,
}
