//! Shared C-ABI struct layouts and exported telemetry globals for scope runtime
//! (`am_rt`, `bridge_rt`, `test_rt`, `build_rt`, `refresh_main_rt`,
//! `build_fused_rt`, `build_par_rt`).

use core::ffi::{c_char, c_void};
use core::mem::{offset_of, size_of};

use crate::f2::cube::abi::{
    SiftScopeAbsorbedC, SiftScopeDimDescC, SiftScopeParMergePlanC, SiftScopePoolBudgetC,
    SiftScopeRowHitsC, SiftScopeShapeC, SiftScopeWriteC, StringInfoDataC,
};
use crate::shared::SiftPartDesc;

use crate::scope::store::CStaticCell;
use crate::scope::store::cfg::structs::CScopeMapMeasures;
use crate::scope::store::list::meas_exec::CSiftScopeListMeasures;

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CScopeStampImage {
    pub raw: [u8; 24],
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CScopeLeafShape {
    pub nrows: u64,
    pub nnull: u64,
    pub nzones: u64,
    pub nrise: u64,
}

pub(crate) use crate::f2::consts::SIFT_DERIVED_BUILDING;
pub(crate) use crate::f2::scope::common::{SIFT_DERIVED_READY, SIFT_DERIVED_STALE};
pub(crate) const SIFT_DERIVED_ASYNC: i32 = 1;

pub(crate) use crate::f2::consts::SIFT_MSTEP_DONE;

pub(crate) use crate::f2::consts::SIFT_MSTEP_MORE;

pub(crate) use crate::f2::consts::SIFT_MSTEP_BUSY;

pub(crate) const SIFT_SCOPE_REFRESH_REBUILD: i32 = 0;
pub(crate) const SIFT_SCOPE_REFRESH_READY: i32 = 1;
pub(crate) const SIFT_SCOPE_REFRESH_MORE: i32 = 2;
pub(crate) const SIFT_SCOPE_REFRESH_DEFERRED: i32 = 3;
pub(crate) const SIFT_SCOPE_REFRESH_FRONTIER: i32 = 4;

pub(crate) use crate::f2::consts::NO_DERIVED_TRIGGER;
pub(crate) const SIFT_DTRIG_SCOPE_PAIRS: i32 = 4;

pub(crate) const SIFT_SCOPE_STAGING_SRC_GEN: u64 = u64::MAX - 1;

pub(crate) use crate::f2::consts::{SIFT_ROCOMPAT_SCOPE_BASE_ROWS, SIFT_SCOPEREF_LIVE};
pub(crate) use crate::f2::scope::common::{
    SIFT_SCOPEREF_ACTIVE, SIFT_SCOPEREF_LINEAGE, SIFT_SCOPEREF_PREBUILT,
};

pub(crate) use crate::f2::consts::{
    SIFT_SMETA_CLUSTERED, SIFT_SMETA_CODED_MEM, SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_ENTITY_MONTH,
    SIFT_SMETA_L1_MEAS_ONLY, SIFT_SMETA_L2_ONLY, SIFT_SMETA_NULL_FILTERED,
    SIFT_SMETA_OPEN_NO_CACHE_PUT,
};
pub(crate) use crate::f2::scope::common::{
    SIFT_SMETA_DSETS, SIFT_SMETA_MULTISET, SIFT_SMETA_OPEN_LAZY_TOPK,
};

pub(crate) use crate::f2::scope::common::SIFT_RING_KIND_ORDINAL;
pub(crate) const SIFT_SCOPE_RING_RISING_PCT: u64 = 80;
pub(crate) const SIFT_SCOPE_PART_ALIGN_GRANS: u32 = 6;

pub(crate) use crate::f2::consts::{
    SCOPE_REFRESH_PHASE, SIFT_F2_PHASE_SCOPE, SIFT_SCOPE_SUB_LRU_SLOTS,
};
pub(crate) const SIFT_SCOPE_OVERLAY_MAX_ROWS: u32 = 4_194_304;
pub(crate) const SIFT_BRIDGE_MAX_HOPS: u32 = 4;

pub(crate) use crate::f2::consts::SIFT_SCOPE_DUE_PAIR_EDITS;

/// C ABI mirror of `SiftF2ScopeRefreshes` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopeRefreshes {
    pub full: i32,
    pub parts: i32,
    pub dirty: i32,
    pub combined: i32,
    pub prebuilt_flipped: i32,
    pub prebuilt_patched: i32,
    pub prebuilt_rebuilt: i32,
    pub par_built: i32,
    pub par_workers: i32,
    pub fused: i32,
    pub fused_declined: i32,
    pub fused_sources: i32,
    pub reread_granules: i64,
    pub merge_peak_bytes: i64,
}

pub(crate) static SIFT_F2_SCOPE_REFRESHES: CStaticCell<CScopeRefreshes> =
    CStaticCell::new(CScopeRefreshes {
        full: 0,
        parts: 0,
        dirty: 0,
        combined: 0,
        prebuilt_flipped: 0,
        prebuilt_patched: 0,
        prebuilt_rebuilt: 0,
        par_built: 0,
        par_workers: 0,
        fused: 0,
        fused_declined: 0,
        fused_sources: 0,
        reread_granules: 0,
        merge_peak_bytes: 0,
    });

#[cfg(feature = "testing")]
pub(crate) static SIFT_TEST_F2_SCOPE_CAS_MISSES: CStaticCell<i32> = CStaticCell::new(0);

#[inline]
pub(crate) fn with_refreshes<R>(f: impl FnOnce(&mut CScopeRefreshes) -> R) -> R {
    // SAFETY: single-threaded PostgreSQL backend owns `SIFT_F2_SCOPE_REFRESHES`.
    f(unsafe { &mut *SIFT_F2_SCOPE_REFRESHES.as_ptr() })
}

/// C ABI mirror of `SiftDerivedBase` (32 bytes).
pub use crate::f2::preagg::api::abi::CDerivedBase;

/// C ABI mirror of `SiftDerivedLinkHeader` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDerivedLinkHeader {
    pub _head: [u8; 16],
    pub derived_state: u8,
    pub _pad0: [u8; 7],
    pub synced_base_manifest_version: u64,
    pub total_linked_rows: u64,
    pub total_derived_bytes: u64,
}

/// C ABI mirror of `SiftDerivedLinkEntry` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDerivedLinkEntry {
    pub src_gen: u64,
    pub derived_gen: u64,
    pub src_dv_gen: u64,
    pub src_ndead: u32,
    pub link_flags: u32,
}

/// C ABI mirror of `SiftDerivedRecord` (384 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDerivedRecord {
    pub link: CDerivedLinkEntry,
    pub part: SiftPartDesc,
    pub granule: u32,
    pub _tail: [u8; 36],
}

/// C ABI mirror of `SiftDerivedLedger` (296 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDerivedLedger {
    pub header: CDerivedLinkHeader,
    pub records: *mut CDerivedRecord,
    pub _mid0: [u8; 29],
    pub links_base_rows: bool,
    pub scope_absorbed: bool,
    pub _mid1: [u8; 25],
    pub total_slack_bytes: u64,
    pub _mid2: [u8; 144],
    pub n: i32,
    pub _tail: [u8; 28],
}

/// C ABI mirror of `SiftDerivedBuild` (1920 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDerivedBuild {
    pub ledger: CDerivedLedger,
    pub _mid0: [u8; 24],
    pub am_state: *mut c_void,
    pub _mid1: [u8; 16],
    pub mem: *mut c_void,
    pub publication_cost: u64,
    pub publication_admitted: bool,
    pub _mid2: [u8; 79],
    pub trigger: i32,
    pub _mid3: [u8; 76],
    pub guard: [u8; 1400],
}

/// C ABI mirror of `SiftScopeOptions` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeOptions {
    pub member: i16,
    pub time: i16,
    pub _pad0: u32,
    pub dims: *const c_char,
    pub measures: *const c_char,
    pub topk: i32,
    pub _pad1: u32,
    pub ring_cols: *const c_char,
    pub predicate: *mut c_void,
    pub spec: *mut c_void,
}

/// C ABI mirror of `SiftF2ScopeRun` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CF2ScopeRun {
    pub workers: i32,
    pub concurrent: bool,
    pub sort_resident: bool,
    pub maintenance: bool,
    pub _pad: u8,
}

/// C ABI mirror of `SiftScopeStorage` (40 bytes).
pub use crate::f2::scope::store::types::CScopeStorageFull;

/// C ABI mirror of `SiftScopeLeafStats` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CScopeLeafStats {
    pub shape: CScopeLeafShape,
    pub prev: i64,
    pub min: i64,
    pub max: i64,
    pub dimension: bool,
    pub shape_needed: bool,
    pub range: bool,
    pub started: bool,
    pub inexact: bool,
    pub present: bool,
    pub absent: bool,
    pub _pad: u8,
}

/// C ABI mirror of `SiftF2sShapes` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF2sShapes {
    pub arg: *mut c_void,
    pub direct: Option<unsafe extern "C" fn(*mut c_void, i32) -> bool>,
    pub shape: Option<unsafe extern "C" fn(*mut c_void, i32, *mut CScopeLeafShape)>,
}

pub use crate::shared::CExtVec;

/// C ABI mirror of `SiftPartMove` (40 bytes).
pub use crate::shared::CPartMove;

/// C ABI mirror of `SiftScopeRefreshBudget` (72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeRefreshBudget {
    pub _head: [u8; 40],
    pub pool_budget: SiftScopePoolBudgetC,
}

/// C ABI mirror of `SiftScopeHandoffPlan` (4584 bytes).
pub use crate::f2::scope::store::handoff_exec_rt::CScopeHandoffPlan;

/// C ABI mirror of `SiftScopeBuildSpec` (2688 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeBuildSpec {
    pub shape: SiftScopeShapeC,
    pub bin_cut: [[f64; 2]; 128],
    pub(crate) map_meas: *const CScopeMapMeasures,
    pub list_meas: *const CSiftScopeListMeasures,
    pub dset_filter_meas: i16,
    pub scope_ord: u8,
    pub _pad0: u8,
    pub flags: u32,
    pub member_leaf: i16,
    pub time_leaf: i16,
    pub null_filter_leaf: i16,
    pub topk: u8,
    pub store_l0: bool,
    pub row_filter: bool,
    pub legacy_f2: bool,
    pub opt_stream_v2: bool,
    pub delta_journal_ok: bool,
    pub _pad1: [u8; 4],
    pub delta_out: *mut StringInfoDataC,
    pub no_opt_streams: bool,
    pub ntopk_rings: u8,
    pub extra_leaf: [i16; 3],
    pub schema_hash: u64,
    pub meta_epoch: u64,
    pub mem_budget: u64,
    pub pool_limit: u64,
    pub pool_budget: *mut SiftScopePoolBudgetC,
    pub nrows: u64,
    pub slice_base: u32,
    pub stamps: [CScopeStampImage; 3],
    pub dim_desc: [SiftScopeDimDescC; 8],
    pub _pad2: u32,
    pub append_dict: *const *const c_char,
    pub append_dict_len: *const u32,
    pub append_dict_n: u32,
    pub _pad3: u32,
    pub output: *mut SiftScopeWriteC,
    pub scratch: *mut SiftScopeWriteC,
    pub partial: bool,
    pub multi_part_ids: bool,
    pub l1_full_shape: bool,
    pub _pad4: u8,
    pub key_shard_id: u32,
    pub key_shard_n: u32,
    pub _pad5: u32,
    pub em_hll: *mut u8,
    pub em_dropped: *mut u32,
    pub end_peak_bytes: *mut u64,
    pub envelope: *mut c_void,
    pub dirty_keys_out: *mut *mut i64,
    pub ndirty_keys_out: *mut u32,
    pub rebuild_cost: Option<unsafe extern "C" fn(*mut c_void, *const i64, u32, u64, u64) -> bool>,
    pub rebuild_arg: *mut c_void,
    pub defer_rebuild: *mut bool,
    pub defer_rebuild_reason: *mut *const c_char,
    pub remapped_compaction: bool,
    pub retired_lossless: bool,
    pub _pad6: [u8; 6],
    pub absorbed: *const SiftScopeAbsorbedC,
    pub old_src: *const c_void,
    pub taken_src: *const c_void,
    pub moves: bool,
    pub _pad7: [u8; 7],
    pub held: *const SiftScopeRowHitsC,
    pub source: *const c_void,
}

/// C ABI mirror of `SiftF2PartDiff` (112 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF2PartDiff {
    pub retired: *mut u64,
    pub nretired: u32,
    pub nbridged: u32,
    pub added: *mut c_void,
    pub added_bytes: *mut u64,
    pub nadded: u32,
    pub min_added: u32,
    pub nkept: u32,
    pub _pad0: u32,
    pub added_rows: u64,
    pub bridged_rows: u64,
    pub kept_rows: u64,
    pub unmerged_rows: u64,
    pub absorbable_rows: u64,
    pub absorbing: *mut u64,
    pub nabsorbing: u32,
    pub delta_partitions: u32,
    pub partial: bool,
    pub no_v3_skip: bool,
    pub _pad1: [u8; 6],
}

/// C ABI mirror of `SiftScopeInput` (4056 bytes).
pub use crate::f2::scope::store::types::CScopeInput;

pub use sift_pg_f2_storage::host::CScopeDimPlan;

/// C ABI mirror of `SiftHandoffLen` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CHandoffLen {
    pub shm_len: u64,
    pub raw_len: u64,
    pub disk_len: u64,
}

/// C ABI mirror of `SiftLz4Reader` (1376 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLz4Reader {
    pub _head: [u8; 24],
    pub blk: u32,
    pub nslots: u32,
    pub raw_len: u64,
    pub _tail: [u8; 1336],
}

/// C ABI mirror of `SiftHandoffWriter` (1456 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CHandoffWriter {
    pub _head: [u8; 24],
    pub raw_len: u64,
    pub _mid: [u8; 24],
    pub file: *mut sift_abi::HostBufFile,
    pub _tail: [u8; 1392],
}

/// C ABI mirror of `SiftHandoffReader` (1392 bytes; 1456 under `testing`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CHandoffReader {
    pub _head: [u8; 8],
    pub file: *mut c_void,
    pub lz4: CLz4Reader,
    #[cfg(feature = "testing")]
    pub _tail: [u8; 64],
}

/// C ABI mirror of `SiftMemTracker` (112 bytes).
pub use sift_pg_base::abi::engine::CMemTracker;

/// C ABI mirror of `FuseScope` (35168 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CFuseScope {
    pub ord: i32,
    pub nrings: i32,
    pub ring_leaf: [i32; 3],
    pub _pad0: u32,
    pub ring_unit: [i64; 3],
    pub excl_leaf: i32,
    pub _pad1: u32,
    pub gen_val: u64,
    pub(crate) maps: CScopeMapMeasures,
    pub lists: CSiftScopeListMeasures,
    pub spec: CScopeBuildSpec,
    pub em_dropped: u32,
    pub dict_n: u32,
    pub dict_lens_off: usize,
    pub dict_data_off: usize,
    pub pairs: [u8; 80],
    pub pairs_off: usize,
    pub merge_active: bool,
    pub _pad2: [u8; 7],
    pub merge_peak_bytes: u64,
    pub merge_plan: SiftScopeParMergePlanC,
}

pub use sift_pg_f2_storage::host::CFuseHdr;

pub use sift_pg_f2_storage::host::CFuseBuilder;

pub use sift_pg_f2_storage::host::CF2ScopeFuse;

/// C ABI mirror of `FuseParSrcs` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CFuseParSrcs {
    pub files: *mut *mut sift_abi::HostBufFile,
    pub readers: *mut CLz4Reader,
    pub metas: *mut crate::f2::cube::abi::SiftScopeMetaC,
    pub src: *mut crate::f2::cube::abi::SiftScopeMergeSrcC,
    pub reader_open: *mut bool,
    pub meta_open: *mut bool,
    pub nsrc: i32,
    pub owns_files: bool,
    pub _pad: [u8; 3],
}

/// C ABI mirror of `SiftBuildSharedCodecs` (13616 bytes).
pub use crate::shared::CBuildSharedCodecs;

const _: () = {
    assert!(size_of::<CScopeRefreshes>() == 64);
    assert!(offset_of!(CScopeRefreshes, reread_granules) == 48);
    assert!(size_of::<CDerivedBase>() == 32);
    assert!(size_of::<CDerivedLinkHeader>() == 48);
    assert!(offset_of!(CDerivedLinkHeader, derived_state) == 16);
    assert!(size_of::<CDerivedRecord>() == 384);
    assert!(offset_of!(CDerivedRecord, part) == 32);
    assert!(size_of::<CDerivedLedger>() == 296);
    assert!(offset_of!(CDerivedLedger, links_base_rows) == 85);
    assert!(offset_of!(CDerivedLedger, scope_absorbed) == 86);
    assert!(offset_of!(CDerivedLedger, total_slack_bytes) == 112);
    assert!(offset_of!(CDerivedLedger, n) == 264);
    assert!(size_of::<CDerivedBuild>() == 1920);
    assert!(offset_of!(CDerivedBuild, am_state) == 320);
    assert!(offset_of!(CDerivedBuild, mem) == 344);
    assert!(offset_of!(CDerivedBuild, publication_cost) == 352);
    assert!(offset_of!(CDerivedBuild, publication_admitted) == 360);
    assert!(offset_of!(CDerivedBuild, trigger) == 440);
    assert!(offset_of!(CDerivedBuild, guard) == 520);
    assert!(size_of::<CScopeOptions>() == 56);
    assert!(size_of::<CF2ScopeRun>() == 8);
    assert!(size_of::<CScopeStorageFull>() == 40);
    assert!(size_of::<CScopeLeafStats>() == 64);
    assert!(size_of::<CF2sShapes>() == 24);
    assert!(size_of::<CExtVec>() == 16);
    assert!(size_of::<CPartMove>() == 40);
    assert!(size_of::<CScopeRefreshBudget>() == 72);
    assert!(size_of::<CScopeHandoffPlan>() == 4584);
    assert!(size_of::<CScopeBuildSpec>() == 2688);
    assert!(offset_of!(CScopeBuildSpec, map_meas) == 2120);
    assert!(offset_of!(CScopeBuildSpec, extra_leaf) == 2170);
    assert!(offset_of!(CScopeBuildSpec, stamps) == 2228);
    assert!(offset_of!(CScopeBuildSpec, dim_desc) == 2300);
    assert!(offset_of!(CScopeBuildSpec, output) == 2520);
    assert!(offset_of!(CScopeBuildSpec, absorbed) == 2640);
    assert!(offset_of!(CScopeBuildSpec, source) == 2680);
    assert!(size_of::<CF2PartDiff>() == 112);
    assert!(size_of::<CScopeInput>() == 4056);
    assert!(size_of::<CScopeDimPlan>() == 32);
    assert!(size_of::<CHandoffLen>() == 24);
    assert!(size_of::<CLz4Reader>() == 1376);
    assert!(size_of::<CHandoffWriter>() == 1456);
    #[cfg(not(feature = "testing"))]
    assert!(size_of::<CHandoffReader>() == 1392);
    #[cfg(feature = "testing")]
    assert!(size_of::<CHandoffReader>() == 1456);
    assert!(size_of::<CMemTracker>() == 112);
    assert!(size_of::<CFuseScope>() == 35168);
    assert!(offset_of!(CFuseScope, spec) == 16784);
    assert!(offset_of!(CFuseScope, merge_plan) == 19600);
    assert!(size_of::<CFuseHdr>() == 104);
    assert!(size_of::<CFuseBuilder>() == 20056);
    assert!(size_of::<CF2ScopeFuse>() == 280);
    assert!(size_of::<CFuseParSrcs>() == 56);
    assert!(size_of::<CBuildSharedCodecs>() == 13616);
};
