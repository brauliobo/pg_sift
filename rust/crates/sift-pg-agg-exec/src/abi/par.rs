use crate::abi::agg::CSiftHugeBytes;
use crate::abi::spec::{CSiftAggScanStats, CSiftAggSpec};
use crate::abi::win_topn::CSiftAggScanSrc;
use crate::group::abi::{CSiftAggGroup, CSiftMemTracker};
use crate::group::fast::CSiftInlineKey16;
use crate::scan::stats::CSiftAggParWorkerStats;
use core::ffi::{c_int, c_void};
use core::sync::atomic::{AtomicU32, AtomicU64};
use sift_abi::HostMemCtx;
pub use sift_abi::agg::SCMP_EQ;
pub use sift_abi::col::SIFT_COLTAG_UNKNOWN;
pub use sift_abi::format::SIFT_GRANULE_ROWS;
pub use sift_agg_exec::par_abi_consts::*;
pub use sift_agg_exec::par_abi_types::{
    CSiftAggDistRec, CSiftAggParShape, CSiftMorsel, CSiftMorselLanePlan, CSiftRadixSpillDir,
};
pub const SIFT_RADIX_CHUNK_SIZE: usize = 65_536;
pub const SIFT_RADIX_NO_CHUNK: u32 = u32::MAX;
pub use crate::consts::{SIFT_MAX_RADIX_PARTS, SIFT_RADIX_MAX_WORKERS};
pub const SIFT_RADIX_PAYLOAD: u32 = (SIFT_RADIX_CHUNK_SIZE - 128) as u32;
pub use crate::consts::SIFT_TOURN_MAX_K;
pub use crate::consts::{AGG_RESET_EXPORT, AGG_RESET_RECYCLE, SSO_SCAN};
pub use crate::consts::{AGGGEN_NULL, SIFT_TSLOT_INLINE};
pub use crate::consts::{SIFT_PAR_GROUP_LOW, SIFT_PAR_GROUP_TOPK_MAX};
pub use crate::consts::{SIFT_PAR_WORD_AGGS, SIFT_TS_LEAVES_MAX};
pub use sift_abi::pg::DEBUG1 as PG_DEBUG1;
pub use sift_pg_base::abi::consts::AGGGEN_INIT;
pub use sift_pg_base::abi::consts::PG_LOG;
pub use sift_pg_base::abi::consts::SAGG_J_RANGE_SMALL;
pub use sift_pg_base::abi::consts::SIFT_AGG_BQ_RELID;
pub use sift_pg_base::abi::consts::SIFT_BUDGET_WORK_MEM;
pub use sift_pg_base::abi::consts_shared::AGG_REFUSE_COST;
pub use sift_pg_base::abi::consts_shared::SIFT_BUDGET_HASH_MEM;
pub use sift_pg_base::abi::engine::plan::AGG_REFUSE_NO_SOURCE;
pub type SiftAggRecPutFn = unsafe extern "C" fn(*mut c_void, *const u8, u32);
pub type SiftAggRecRoomFn = unsafe extern "C" fn(*mut c_void, u64, u32) -> *mut u8;
pub type SiftRadixBlockFn = unsafe extern "C" fn(*mut c_void, *const u8, u32);
pub type SiftRadixConsumeFn = unsafe extern "C" fn(*mut c_void, *const c_void, u32);
/// C-ABI mirror of `SiftAggRecHdr` (`src/agg/gen/gen.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggRecHdr {
    pub len: u32,
    pub set_idx: u16,
    pub flags: u16,
    pub hash64: u64,
    pub key: CSiftInlineKey16,
}
/// C-ABI mirror of `SiftAggRecSink` (`src/agg/gen/gen.h`, size 24).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggRecSink {
    pub put: Option<SiftAggRecPutFn>,
    pub room: Option<SiftAggRecRoomFn>,
    pub arg: *mut c_void,
}
/// C-ABI mirror of `SiftParPartialRing` (`src/agg/gen/gen.h`, size 128, align 128).
#[repr(C, align(128))]
#[derive(Debug)]
pub struct CSiftParPartialRing {
    pub total_recs: AtomicU64,
    pub total_bytes: AtomicU64,
    pub max_chunks: u32,
    pub pad: u32,
    _tail: [u8; 104],
}
/// C-ABI mirror of `SiftParMemBudget` (`src/core/scan_types.h`, size 128, align 128).
#[repr(C, align(128))]
#[derive(Debug)]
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
/// C-ABI mirror of `SiftAggParDsmHdr` (`src/agg/gen/gen.h`, size 1536, align 128).
#[repr(C, align(128))]
#[derive(Debug)]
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
sift_pg_base::from_zeros!(CSiftAggParDsmHdr);
impl CSiftAggParDsmHdr {
    #[inline]
    pub unsafe fn coord(&mut self) -> *mut CSiftParCoord {
        unsafe { (self as *mut Self).byte_add(self.coord_off).cast() }
    }
    #[inline]
    pub unsafe fn morsels(&mut self) -> *mut CSiftMorselQueue {
        unsafe { (self as *mut Self).byte_add(self.morsel_off).cast() }
    }
    #[inline]
    pub unsafe fn stats(&mut self, pid: i32) -> *mut CSiftAggParWorkerStats {
        unsafe {
            (self as *mut Self)
                .byte_add(self.stats_off)
                .cast::<CSiftAggParWorkerStats>()
                .offset(pid as isize)
        }
    }
    #[inline]
    pub unsafe fn dist_total(&mut self, s: u32) -> *const AtomicU64 {
        unsafe {
            (self as *mut Self)
                .byte_add(self.dist_off + (s as usize) * 128)
                .cast()
        }
    }
    #[inline]
    pub unsafe fn staged_starts(&self) -> *mut u64 {
        unsafe {
            (self as *const Self as *mut Self)
                .byte_add(self.staged_dead_off)
                .cast()
        }
    }
}
/// C-ABI mirror of `SiftRadixPart` (`src/agg/gen/gen.h`, size 128, align 128).
#[repr(C, align(128))]
#[derive(Debug)]
pub struct CSiftRadixPart {
    pub head: AtomicU64,
    pub rollover: u8,
    _pad0: [u8; 7],
    pub est_rows: AtomicU64,
    pub spilled: AtomicU32,
    _pad1: [u8; 100],
}
/// C-ABI mirror of `SiftRadixChunk` (`src/agg/gen/gen.h`, size 128, align 128).
#[repr(C, align(128))]
#[derive(Debug)]
pub struct CSiftRadixChunk {
    pub next_chunk: u32,
    pub committed: AtomicU32,
    _pad: [u8; 120],
}
/// C-ABI mirror of `SiftParCoord` (`src/agg/gen/gen.h`, size 37760, align 128).
#[repr(C, align(128))]
#[derive(Debug)]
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
/// C-ABI mirror of `SiftMorselQueue` prefix (`src/core/scan_types.h`, align 256).
#[repr(C, align(256))]
#[derive(Debug)]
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
pub use sift_pg_base::abi::agg_types::{CSiftExecDictStats, CSiftParPartHdr, CSiftParPlan};
/// C-ABI mirror of `SiftAggParEngine` (`src/agg/gen/gen.h`, size 168).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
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
sift_pg_base::from_zeros!(CSiftAggParEngine);

/// C-ABI mirror of `SiftAggParRun` (`src/agg/gen/gen.h`).
#[repr(C)]
#[derive(Debug)]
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
/// C-ABI mirror of `SiftAggParOwner` (`src/agg/par/ffi.h`, size 40).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggParOwner {
    pub grant: [u8; 32],
    pub launch: *mut sift_abi::handles::ParallelContext,
}
/// C-ABI mirror of `MemoryContextCallback` (size 24).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMemoryContextCallback {
    pub func: Option<unsafe extern "C" fn(*mut c_void)>,
    pub arg: *mut c_void,
    pub next: *mut CMemoryContextCallback,
}
/// C-ABI mirror of `SiftAggParNode` (`src/agg/par/ffi.h`, size 1064).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggParNode {
    pub owner: CSiftAggParOwner,
    pub cleanup: CMemoryContextCallback,
    pub spec: *const CSiftAggSpec,
    pub desc: *mut sift_abi::PgTupleDesc,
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
    pub snap: *mut sift_abi::HostSnap,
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
/// C-ABI mirror of `ParEnv` (`src/agg/par/ffi.h`, size 54752).
#[repr(C)]
#[derive(Debug)]
pub struct CParEnv {
    pub spec: *const CSiftAggSpec,
    pub part_spec: CSiftAggSpec,
    pub scan_spec: CSiftAggSpec,
    pub cx: *mut HostMemCtx,
    pub scan_cx: *mut HostMemCtx,
    pub desc: *mut sift_abi::PgTupleDesc,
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
    pub snap: *mut sift_abi::HostSnap,
    pub scan: *mut *mut sift_abi::handles::SiftAggScan,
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
/// C-ABI mirror of `ParLocal` (`src/agg/par/ffi.h`, size 144).
#[repr(C)]
#[derive(Debug)]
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
sift_pg_base::from_zeros!(CParLocal);
