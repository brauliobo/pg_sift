use crate::abi::vec::CSiftBatchSel;
use crate::shared::exec_abi_vec::CSiftVec;
use crate::shared::exec_consts::SIFT_AMEM_COUNT;
use crate::shared::exec_vexpr_expr_str::CSiftAggCol;
use crate::shared::plan::abi_star::CSiftStarDim;
use core::ffi::{c_char, c_int, c_void};
use sift_abi::HostMemCtx;
pub use sift_agg_exec::spec_abi_types::CSiftAggFoldCol;
use sift_vec::VEC_LEN;
pub const SIFT_CACHE_CLS_COUNT: usize = 4;
pub const SIFT_VET_NWHY: usize = 6;
pub use crate::consts::SIFT_AGG_MAX_KEYS;
pub use sift_pg_base::abi::agg_types::{
    CSiftAggBin, CSiftAggCall, CSiftAggExt, CSiftAggRowOut, CSiftAggSpec, CSiftAggXCmp, CSiftAggXDim, CSiftAggXElem,
    CSiftAggXSeries, CSiftAggXTest, SIFT_AGG_MAX_DCOLS, SIFT_AGG_MAX_FCOLS, SIFT_AGG_MAX_TOPK_ITEMS,
    SIFT_AGG_RESID_COLS, SIFT_AGG_XCMPS,
};
pub use sift_pg_base::abi::consts::{SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS};
pub const SIFT_AGG_SERIES_DIM: usize = SIFT_STAR_MAX_DIMS + 1;
pub use crate::consts::SIFT_AGG_XTESTS;
pub use sift_abi::agg::{MAX_ELEMENT_COLUMNS as SIFT_AGG_XELEM_COLS, MAX_UNNEST_STREAMS as SIFT_AGG_XSTREAMS};
/// C-ABI mirror of `SiftScanCacheStats` (`src/core/cachebudget.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScanCacheStats {
    pub hits: [u64; SIFT_CACHE_CLS_COUNT],
    pub misses: [u64; SIFT_CACHE_CLS_COUNT],
}
/// C-ABI mirror of `SiftDeltaStats` (`src/core/store/ops.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDeltaStats {
    pub direct: u64,
    pub parts: u64,
    pub granules: u64,
    pub residual: u64,
    pub updates: u64,
    pub ignored: u64,
    pub deletes: u64,
    pub inserts: u64,
    pub peak: u64,
    pub partitions: u64,
    pub pages: u64,
    pub reason: [c_char; 40],
}
sift_pg_base::from_zeros!(CSiftDeltaStats);
/// C-ABI mirror of `SiftAggScanStats` (`src/agg/engine.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggScanStats {
    pub batches: u64,
    pub grans: u64,
    pub grans_pruned_zone: u64,
    pub grans_pruned_bloom: u64,
    pub grans_pruned_skip: u64,
    pub grans_pruned_dict: u64,
    pub sparse_decodes: u64,
    pub grans_pruned_tid: u64,
    pub grans_pruned_router: u64,
    pub l0_slabs_read: u64,
    pub bytes_compressed: u64,
    pub bytes_decoded: u64,
    pub cache: CSiftScanCacheStats,
    pub window_granules: u64,
    pub window_parts: u64,
    pub window_batches: u64,
    pub aio_batches: u64,
    pub aio_blocks: u64,
    pub grans_threaded: u64,
    pub grans_replayed: u64,
    pub grans_pruned_search: u64,
    pub point_rows: u64,
    pub src_filters: u64,
    pub rows: u64,
    pub heap_vet_rows: u64,
    pub heap_vet_blocks: u64,
    pub heap_vet_why: [u64; SIFT_VET_NWHY],
    pub log_vet_rows: u64,
    pub heap_rows_dead: u64,
    pub dirty_rows: u64,
    pub derived_preagg_used: bool,
    pub derived_preagg_cube_set: bool,
    pub derived_preagg_cube: i16,
    pub derived_preagg_oid: u32,
    pub coverage: CSiftDeltaStats,
    pub global_rollups_used: u64,
    pub unmerged_delta_parts: u64,
    pub grans_preagg: u64,
    pub grans_preagg_delta: u64,
    pub grans_preagg_super: u64,
    pub grans_preagg_net: u64,
    pub grans_except_read: u64,
    pub heap_reread_rows: u64,
    pub grans_reread: u64,
    pub chunks: u64,
    pub bridge_tids: u64,
    pub bridge_rows: u64,
    pub global_order_reads: u64,
    pub global_order_fetches: u64,
    pub dist_stream_units: u32,
    pub dist_stream_given_up: bool,
    pub run_heads: u64,
    pub rows_skipped: u64,
    pub dict_mat_elems: u64,
    pub xtest_elems_tested: u64,
    pub dim_probes: u64,
}
sift_pg_base::from_zeros!(CSiftAggScanStats);
/// C-ABI mirror of `SiftAggExplainStats` (`src/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggExplainStats {
    pub parts_scanned: u64,
    pub parts_pruned_key: u64,
    pub parts_pruned_time: u64,
    pub l0_slabs_read: u64,
    pub coverage: CSiftDeltaStats,
    pub global_rollups_used: u64,
    pub unmerged_delta_parts: u64,
    pub grans_scanned: u64,
    pub grans_pruned_zone: u64,
    pub grans_pruned_bloom: u64,
    pub grans_pruned_skip: u64,
    pub grans_pruned_search: u64,
    pub grans_pruned_dict: u64,
    pub grans_pruned_tid: u64,
    pub grans_pruned_router: u64,
    pub grans_preagg: u64,
    pub grans_preagg_delta: u64,
    pub grans_preagg_super: u64,
    pub grans_preagg_net: u64,
    pub grans_except_read: u64,
    pub grans_reread: u64,
    pub src_filters: u64,
    pub point_rows: u64,
    pub bytes_compressed: u64,
    pub bytes_decoded: u64,
    pub cache: CSiftScanCacheStats,
    pub planned_preagg_oid: u32,
    pub actual_preagg_oid: u32,
    pub actual_preagg_cube: i16,
    pub derived_preagg_used: bool,
    pub actual_preagg_cube_set: bool,
    pub cfilt_grans_total: u64,
    pub cfilt_grans_hit: u64,
    pub cfilt_dict: u64,
    pub cfilt_rle: u64,
    pub cfilt_forbit: u64,
    pub cfilt_delta: u64,
    pub cfilt_fsst: u64,
    pub cfilt_alp: u64,
    pub late_mat_early_exits: u64,
    pub late_mat_saved_bytes: u64,
    pub sparse_decodes: u64,
    pub adapt_reorders: u64,
    pub window_granules: u64,
    pub window_parts: u64,
    pub window_batches: u64,
    pub grans_threaded: u64,
    pub grans_replayed: u64,
    pub aio_batches: u64,
    pub aio_blocks: u64,
    pub sip_probes: u64,
    pub sip_passed: u64,
    pub sip_grans_pruned: u64,
    pub sip_bytes: u64,
    pub bm25_hits: u64,
    pub hybrid_col_grans: u64,
    pub peak_mem_bytes: u64,
    pub budget_mem_bytes: u64,
    pub spill_count: u64,
    pub spill_bytes: u64,
    pub spill_partitions: u64,
    pub mem_comp_peak: [u64; SIFT_AMEM_COUNT],
    pub scope_l2_hits: u64,
    pub scope_topk_ring_rows: u64,
    pub scope_topk_spill_rows: u64,
    pub heap_vet_rows: u64,
    pub log_vet_rows: u64,
    pub heap_vet_blocks: u64,
    pub heap_rows_dead: u64,
    pub heap_vet_why: [u64; SIFT_VET_NWHY],
    pub group_mode: *const c_char,
    pub par_strategy: *const c_char,
    pub par_morsels_stolen: u64,
    pub par_radix_parts: u64,
    pub par_partial_recs: u64,
    pub par_partial_bytes: u64,
    pub par_ran: bool,
    pub par_escalated: bool,
    pub fallback_reason: *const c_char,
    pub dict_shared_hits: i64,
    pub dict_shared_misses: i64,
    pub dict_mat_elems: u64,
    pub xtest_elems_tested: u64,
    pub dim_probes: u64,
}
sift_pg_base::from_zeros!(CSiftAggExplainStats);

/// C-ABI mirror of `SiftAggPipeGate` (`src/agg/accumulator.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggPipeGate {
    pub reach: *const c_void,
    pub reach_arg: *mut c_void,
    pub raise: *const c_void,
    pub raise_jexpr: *const c_void,
    pub raise_arg: *const c_void,
    pub key_col: [c_int; SIFT_STAR_MAX_DIMS],
    pub raise_groups: bool,
    pub groups_col: c_int,
    pub filter_col: *const c_int,
    pub first: [u32; 1 + SIFT_STAR_MAX_DIMS],
    pub first_col: [c_int; 1 + SIFT_STAR_MAX_DIMS],
    pub late_row: *mut sift_abi::PgErrorData,
    pub exists_err: *mut sift_abi::PgErrorData,
    pub exists_stage: c_int,
    pub joined_off: *const bool,
    pub derive_on: *const bool,
}
sift_pg_base::from_zeros!(CSiftAggPipeGate);
/// C-ABI mirror of `SiftAggPipeBatch` (`src/agg/pipe_int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggPipeBatch {
    pub vec: *mut CSiftVec,
    pub valid: *mut u64,
    pub nan: *mut u64,
    pub data: *mut *mut u8,
    pub root_idx: [u16; VEC_LEN],
    pub own: CSiftBatchSel,
    pub bs: *mut CSiftBatchSel,
}
/// C-ABI mirror of `SiftAggPipe` (`src/agg/accumulator.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggPipe {
    pub spec: *const CSiftAggSpec,
    pub group: *mut c_void,
    pub sink: *const c_void,
    pub sink_arg: *mut c_void,
    pub rows: *mut c_void,
    pub nfact: c_int,
    pub nslots: c_int,
    pub ndims: c_int,
    pub dim: [*const CSiftStarDim; SIFT_STAR_MAX_DIMS],
    pub found: [*const c_void; SIFT_STAR_MAX_DIMS],
    pub found_slot: [c_int; SIFT_STAR_MAX_DIMS],
    pub nparts: [u32; SIFT_STAR_MAX_DIMS],
    pub held: u32,
    pub part: [u32; SIFT_STAR_MAX_DIMS],
    pub fslot: [[c_int; SIFT_STAR_MAX_KEYS]; SIFT_STAR_MAX_DIMS],
    pub kexpr: [[*mut crate::pipe::direct::CSiftAggKeyExpr; SIFT_STAR_MAX_KEYS]; SIFT_STAR_MAX_DIMS],
    pub pay_slot: [c_int; SIFT_AGG_SERIES_DIM + 1],
    pub series_lo: *mut crate::pipe::direct::CSiftAggKeyExpr,
    pub series_hi: *mut crate::pipe::direct::CSiftAggKeyExpr,
    pub series_row: *mut u32,
    pub series_b: *mut CSiftAggPipeBatch,
    pub njoined: c_int,
    pub row_jexpr: bool,
    pub joined_valid: *mut bool,
    pub joined: *mut *mut crate::pipe::direct::CSiftAggKeyExpr,
    pub r#type: *mut u32,
    pub typlen: *mut i16,
    pub typbyval: *mut bool,
    pub resid: *mut c_void,
    pub rslot: [c_int; SIFT_AGG_RESID_COLS],
    pub resid_below: [c_int; SIFT_STAR_MAX_DIMS],
    pub key_slot: *mut c_int,
    pub arg_slot: *mut c_int,
    pub keyvec: *mut *mut CSiftVec,
    pub argvec: *mut *mut CSiftVec,
    pub r#match: *mut u32,
    pub fact_idx: *mut u16,
    pub dim_row: *mut u32,
    pub semi_slot: c_int,
    pub semi_seen: *mut u64,
    pub gate: *const CSiftAggPipeGate,
    pub pass_dim: c_int,
    pub pre_mask: u32,
    pub pre_match: [*const u32; SIFT_STAR_MAX_DIMS],
    pub lvl: [*mut CSiftAggPipeBatch; SIFT_STAR_MAX_DIMS + 1],
    pub fclause: *mut c_void,
    pub cx: *mut HostMemCtx,
    pub rows_out: u64,
    pub dim_probes: u64,
}
sift_pg_base::from_zeros!(CSiftAggPipe);
#[inline]
pub fn agg_col_same(a: &CSiftAggCol, b: &CSiftAggCol) -> bool {
    a.attno == b.attno
        && a.typid == b.typid
        && a.jleaf == b.jleaf
        && a.jmember == b.jmember
        && a.jtype == b.jtype
        && a.jsonb_cast == b.jsonb_cast
        && a.jint == b.jint
        && a.src == b.src
        && a.dim == b.dim
        && a.slot == b.slot
        && a.derive == b.derive
}
#[cfg(feature = "host-pg")]
impl CSiftAggPipeGate {
    #[inline]
    pub const fn zero() -> Self {
        Self {
            reach: core::ptr::null(),
            reach_arg: core::ptr::null_mut(),
            raise: core::ptr::null(),
            raise_jexpr: core::ptr::null(),
            raise_arg: core::ptr::null(),
            key_col: [0; SIFT_STAR_MAX_DIMS],
            raise_groups: false,
            groups_col: 0,
            filter_col: core::ptr::null(),
            first: [0; 1 + SIFT_STAR_MAX_DIMS],
            first_col: [0; 1 + SIFT_STAR_MAX_DIMS],
            late_row: core::ptr::null_mut(),
            exists_err: core::ptr::null_mut(),
            exists_stage: 0,
            joined_off: core::ptr::null(),
            derive_on: core::ptr::null(),
        }
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggScanArm {
    pub spec: *const CSiftAggSpec,
    pub group: *mut crate::group::abi::CSiftAggGroup,
    pub stats: *mut CSiftAggScanStats,
    pub gate: *const crate::filter::eval::CSiftClause,
    pub star: *mut sift_abi::handles::SiftAggStarRun,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftHybridScan {
    pub heap: *mut sift_abi::HostRel,
    pub index: *mut sift_abi::HostRel,
    pub snap: *mut sift_abi::HostSnap,
    pub keys: *mut sift_pg_base::sys::pg::ScanKeyData,
    pub nkeys: c_int,
    pub ext_preds: *const sift_pg_core::sys::root::col::abi::SiftColPred,
    pub n_ext_preds: c_int,
    pub leaves: *const c_int,
    pub nleaves: c_int,
    pub bridge: *const sift_pg_base::abi::engine::SiftTidBridge,
    pub granules_seen: *mut u64,
    pub granules_skipped: *mut u64,
    pub parts_skipped: *mut u64,
    pub heap_decide: bool,
    pub quals: *const sift_abi::handles::SiftStoreQuals,
}

use sift_cost::SIFT_GSEL_SPARSE_MAX;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftGranuleSelC {
    pub kind: u32,
    pub nrows: u32,
    pub nselected: u32,
    pub nexcluded: u32,
    pub snapshot_exact: bool,
    pub scope_covered: bool,
    pub pred_covered: bool,
    pub text_covered: bool,
    pub derived_covered: bool,
    pub offsets: [u16; SIFT_GSEL_SPARSE_MAX],
}
pub type HybridTrustedFn = unsafe extern "C" fn(*mut c_void) -> bool;
pub type HybridTrusted = Option<HybridTrustedFn>;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftHybridBatch {
    pub tid: *const u64,
    pub live: *const u64,
    pub score: *const f32,
    pub maybe: *const u64,
    pub n: c_int,
    pub part_slot: u16,
    pub local_g: u32,
    pub exact_vis: bool,
    pub vm_trusted: HybridTrusted,
    pub vm_arg: *mut c_void,
    pub cols: *const c_void,
    pub sel: *const SiftGranuleSelC,
}
pub type SiftHybridSink = unsafe extern "C" fn(*mut c_void, *const CSiftHybridBatch);

pub type HybridRecheckFn = unsafe extern "C" fn(*mut c_void, u64) -> bool;
pub type HybridRecheck = Option<HybridRecheckFn>;
pub type HybridParSbFn = unsafe extern "C" fn(*mut c_void, *mut u32, *mut u32) -> bool;
pub type HybridVerFn = unsafe extern "C" fn(
    *mut c_void,
    *mut sift_abi::ffi::CItemPointerData,
    bool,
    *mut *mut sift_abi::handles::Varlena,
) -> bool;
pub type HybridIndexTextFn = unsafe extern "C" fn(*mut ()) -> *mut ();
/// C-ABI mirror of `SiftHybridStore` (`src/agg/planning.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftHybridStore {
    pub host: c_int,
    pub hot_chains: bool,
    pub exact_quals: bool,
    pub arg: *mut c_void,
    pub scan_quals: crate::c_callback!(*mut c_void, SiftHybridSink, *mut c_void),
    pub scan_bridge: crate::c_callback!(
        *mut c_void,
        *const sift_pg_base::abi::engine::SiftTidBridge,
        SiftHybridSink,
        *mut c_void,
        *mut sift_plan_ir::hybrid_state_abi_types::CSiftHybridStats
    ),
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftHybridOps {
    pub numeric_keys: bool,
    pub facet_docvalues: bool,
    pub scan: Option<unsafe extern "C" fn(*const CSiftHybridScan, SiftHybridSink, *mut c_void)>,
    pub survey: Option<unsafe extern "C" fn(*const CSiftHybridScan) -> u64>,
    pub table_has_preds: Option<unsafe extern "C" fn(*const sift_abi::handles::SiftStoreQuals) -> bool>,
    pub fold_begin: Option<
        unsafe extern "C" fn(
            *const CSiftAggSpec,
            *mut crate::group::abi::CSiftAggGroup,
            *mut sift_abi::HostRel,
            *mut sift_abi::HostRel,
            *mut sift_abi::HostSnap,
            *mut CSiftAggScanStats,
            HybridRecheck,
            *mut c_void,
        ) -> *mut sift_abi::handles::SiftAggScan,
    >,
    pub fold_cols:
        Option<unsafe extern "C" fn(*const sift_abi::handles::SiftAggScan, *mut c_int) -> *const CSiftAggFoldCol>,
    pub fold_batch_scored: Option<
        unsafe extern "C" fn(
            *mut sift_abi::handles::SiftAggScan,
            *const u64,
            *const u64,
            *const u64,
            *const c_void,
            *const f32,
            c_int,
            HybridTrusted,
            *mut c_void,
        ),
    >,
    pub fold_end: Option<unsafe extern "C" fn(*mut sift_abi::handles::SiftAggScan)>,
    pub can_hybrid: Option<unsafe extern "C" fn(u32, bool) -> bool>,
    pub open_hybrid: Option<
        unsafe extern "C" fn(
            *mut sift_pg_base::sys::pg::EState,
            *const crate::shared::plan::expr_lower::CSiftAggInput,
            *const crate::abi::agg::CSiftAggVexpr,
            *const sift_abi::handles::SiftMatchSet,
            bool,
        ) -> *mut crate::win::partsort::CSiftAggSource,
    >,
    pub batch_scores:
        Option<unsafe extern "C" fn(*mut crate::win::partsort::CSiftAggSource, *mut *const f32, *mut u16) -> bool>,
}
