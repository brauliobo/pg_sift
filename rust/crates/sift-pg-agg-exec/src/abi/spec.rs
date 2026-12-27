//! Shared C-ABI struct mirrors for `execution_kernels` (`SiftAggScanStats`,
//! `SiftAggExplainStats`, `SiftAggSpec`, `SiftAggExt`, `SiftAggPipe*`).
//!
//! All layouts are automatically verified against C headers by
//! `scripts/check/rust-abi.py`.

use crate::consts::SIFT_AGG_MAX_DERIVE;
use crate::shared::exec_consts::SIFT_AMEM_COUNT;
use core::ffi::{c_char, c_int, c_void};
use sift_pg_base::abi::consts::SIFT_STAR_MAX_PAY;

use sift_abi::HostMemCtx;
use sift_vec::VEC_LEN;

use crate::abi::vec::CSiftBatchSel;
use crate::shared::exec_abi_vec::CSiftVec;
use crate::shared::exec_vexpr_expr_str::CSiftAggCol;
use crate::shared::plan::abi_star::CSiftStarDim;
use crate::vexpr::expr_str::CSiftAggDerive;

use crate::group::topk::CSiftAggTopKItem;

pub const SIFT_CACHE_CLS_COUNT: usize = 4;
pub const SIFT_VET_NWHY: usize = 6;
pub use crate::consts::SIFT_AGG_MAX_KEYS;
pub const SIFT_AGG_MAX_DCOLS: usize = 8;
pub const SIFT_AGG_MAX_FCOLS: usize = 128;
pub const SIFT_AGG_MAX_TOPK_ITEMS: usize = 12;
pub use sift_pg_base::abi::consts::SIFT_STAR_MAX_DIMS;
pub use sift_pg_base::abi::consts::SIFT_STAR_MAX_KEYS;
pub const SIFT_AGG_RESID_COLS: usize = 16;
pub const SIFT_AGG_SERIES_DIM: usize = SIFT_STAR_MAX_DIMS + 1;
pub use crate::consts::SIFT_AGG_XTESTS;
pub use sift_abi::agg::MAX_ELEMENT_COLUMNS as SIFT_AGG_XELEM_COLS;
pub use sift_abi::agg::MAX_UNNEST_STREAMS as SIFT_AGG_XSTREAMS;
pub const SIFT_AGG_XCMPS: usize = 4;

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

/// C-ABI mirror of `SiftAggCall` (`src/agg/engine.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggCall<Col = CSiftAggCol> {
    pub kind: u32,
    pub arg: Col,
    pub arg2: Col,
    pub nxcols: c_int,
    pub xcol: [Col; SIFT_AGG_MAX_DCOLS - 1],
    pub fclause: c_int,
    pub dist_fuse_key: i16,
    pub restype: u32,
    pub sep: *const c_void,
}

/// C-ABI mirror of `SiftAggBin` (`src/agg/engine.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CSiftAggBin {
    pub key: c_int,
    pub stride_us: i64,
    pub origin: i64,
    pub date_source: bool,
    pub out_date: bool,
    pub status: u32,
}

/// C-ABI mirror of `SiftAggRowOut` (`src/agg/engine.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggRowOut {
    pub from: u32,
    pub at: c_int,
}

/// C-ABI mirror of `SiftAggSpec` (`src/agg/engine.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggSpec<Key = *mut CSiftAggCol, Col = CSiftAggCol> {
    pub cpu_rows: *const c_void,
    pub scope_weights: *const c_void,
    pub relid: u32,
    pub is_table: bool,
    pub nparts: c_int,
    pub part_index: *mut u32,
    pub part_ncols: c_int,
    pub part_attno: *mut i16,
    pub part_is_table: *mut bool,
    pub prune: *mut c_void,
    pub prune_rels: *mut c_void,
    pub prune_array: *mut c_void,
    pub prune_opt: *mut c_void,
    pub parts_removed: c_int,
    pub parts_none: bool,
    pub part_finish: bool,
    pub nkeys: c_int,
    pub key: Key,
    pub naggs: c_int,
    pub agg: *mut CSiftAggCall<Col>,
    pub nsets: c_int,
    pub set_mask: *mut u32,
    pub nfuncs: c_int,
    pub func: *mut c_void,
    pub fact_quals: *mut c_void,
    pub indexqual: *mut c_void,
    pub nfilters: c_int,
    pub filter: *mut c_void,
    pub nfcols: c_int,
    pub fcol: [CSiftAggCol; SIFT_AGG_MAX_FCOLS],
    pub nbins: c_int,
    pub bin: [CSiftAggBin; SIFT_AGG_MAX_KEYS],
    pub exact_numeric_paths: *mut c_void,
    pub jmembers: *mut c_void,
    pub jsonqual: *mut c_void,
    pub vqual: *mut c_void,
    pub vqual_prune_n: c_int,
    pub vqual_ordered: bool,
    pub ext: *mut CSiftAggExt,
    pub text_indexoid: u32,
    pub text_queries: *mut c_void,
    pub par_strategy: c_int,
    pub par_workers: c_int,
    pub nderive: c_int,
    pub derive: [CSiftAggDerive; SIFT_AGG_MAX_DERIVE],
    pub affine: bool,
    pub aff_type: u32,
    pub aff_lo: i64,
    pub aff_hi: i64,
    pub topn_desc: *mut c_void,
    pub agg_desc: *mut c_void,
    pub serial_because: *const c_char,
    pub derived_preagg: u32,
    pub derived_preagg_cube1: c_int,
    pub derived_list_preagg: u32,
    pub derived_list_uncovered_share: f64,
    pub derived_dead_left_dim1: i8,
    pub derived_list_veto: *mut c_void,
    pub derived_quals_implied: bool,
    pub gen_written: *mut c_void,
    pub key_share: f64,
    pub key_runs: f64,
    pub prune_share_ppm: c_int,
    pub nout: c_int,
    pub out: *mut CSiftAggRowOut,
    pub rows: bool,
    pub groups_est: u32,
    pub topk: u32,
    pub topk_count: *mut c_void,
    pub skip: *mut c_void,
    pub skip_rows: u64,
    pub ntopk: c_int,
    pub topk_item: [CSiftAggTopKItem; SIFT_AGG_MAX_TOPK_ITEMS],
    pub topk_ties: bool,
    pub rows_unbounded: bool,
    pub having: bool,
    pub nord: c_int,
    pub ord: [CSiftAggTopKItem; SIFT_AGG_MAX_TOPK_ITEMS],
    pub ord_expr: *mut c_void,
    pub pgexpr: *mut c_void,
    pub constant_groups: bool,
    pub genref: *mut c_void,
    pub tid_range: bool,
    pub may_raise: bool,
    pub date_range_raises: bool,
    pub fuse_paths_flags: u8,
    pub tid_lo: u64,
    pub tid_hi: u64,
    pub lock_k: u32,
    pub marker: *mut c_void,
    pub route: *mut c_void,
    pub exec: *mut c_void,
}

/// C-ABI mirror of `SiftAggXSeries` (`src/agg/ext.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggXSeries {
    pub lo: c_int,
    pub hi: c_int,
    pub step: i64,
    pub r#type: u32,
    pub left: bool,
}

/// C-ABI mirror of `SiftAggXDim` (`src/agg/ext.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggXDim {
    pub mode: u32,
    pub first_row: bool,
    pub probed: bool,
    pub at_most_one: bool,
    pub nkeys: c_int,
    pub null_safe: u32,
    pub guard_dims: u32,
    pub guard_any_row: u32,
    pub fatt: [c_int; SIFT_STAR_MAX_KEYS],
    pub ftype: [u32; SIFT_STAR_MAX_KEYS],
    pub fsrc: [u32; SIFT_STAR_MAX_KEYS],
    pub fdim: [c_int; SIFT_STAR_MAX_KEYS],
    pub fslot: [c_int; SIFT_STAR_MAX_KEYS],
    pub kx: [c_int; SIFT_STAR_MAX_KEYS],
    pub kres: [c_int; SIFT_STAR_MAX_KEYS],
    pub ktype: [u32; SIFT_STAR_MAX_KEYS],
    pub kcol: [i16; SIFT_STAR_MAX_KEYS],
    pub kvarno: [u32; SIFT_STAR_MAX_KEYS],
    pub npay: c_int,
    pub pcol: [i16; SIFT_STAR_MAX_PAY],
    pub ptype: [u32; SIFT_STAR_MAX_PAY],
    pub span: f64,
    pub plan_rows: f64,
    pub sparse: bool,
    pub pvarno: [u32; SIFT_STAR_MAX_PAY],
    pub pres: [c_int; SIFT_STAR_MAX_PAY],
    pub prow_ref: u32,
    pub scope_summary_oid: u32,
    pub scope_ord: c_int,
    pub scope_keys: *mut c_void,
}

/// C-ABI mirror of `SiftAggXElem` (`src/agg/ext.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggXElem {
    pub r#fn: u32,
    pub attno: c_int,
    pub r#type: u32,
    pub group_leaf: c_int,
    pub image: u32,
    pub key: *mut c_char,
    pub left: bool,
    pub semi: bool,
    pub vread: u32,
    pub ncols: c_int,
    pub col_leaf: [c_int; SIFT_AGG_XELEM_COLS],
    pub col_type: [u32; SIFT_AGG_XELEM_COLS],
    pub col_kind: [bool; SIFT_AGG_XELEM_COLS],
    pub col_valid_type: [u32; SIFT_AGG_XELEM_COLS],
}

/// C-ABI mirror of `SiftAggXCmp` (`src/agg/ext.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggXCmp {
    pub op: c_int,
    pub elem: c_int,
    pub outer: c_int,
    pub outer_type: u32,
    pub group: c_int,
}

/// C-ABI mirror of `SiftAggXTest` (`src/agg/ext.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggXTest {
    pub need: c_int,
    pub nullable: bool,
    pub joined: bool,
    pub stream: c_int,
    pub doc_leaf: c_int,
    pub dim: c_int,
    pub ndims: c_int,
    pub stage: c_int,
    pub ncmps: c_int,
    pub cmp: [CSiftAggXCmp; SIFT_AGG_XCMPS],
}

/// C-ABI mirror of `SiftAggExt` (`src/agg/ext.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggExt {
    pub ndims: c_int,
    pub dim: [CSiftAggXDim; SIFT_STAR_MAX_DIMS],
    pub series: CSiftAggXSeries,
    pub kexpr: *mut c_void,
    pub jexpr: *mut c_void,
    pub resid: *mut c_void,
    pub on: [*mut c_void; SIFT_STAR_MAX_DIMS],
    pub nrcol: c_int,
    pub rcol: [CSiftAggCol; SIFT_AGG_RESID_COLS],
    pub unnest: bool,
    pub row_tests: bool,
    pub elem: CSiftAggXElem,
    pub nstreams: c_int,
    pub streams: [CSiftAggXElem; SIFT_AGG_XSTREAMS - 1],
    pub r#where: *mut c_void,
    pub elem_where: *mut c_void,
    pub ntests: c_int,
    pub test: [CSiftAggXTest; SIFT_AGG_XTESTS],
    pub test_quals: *mut c_void,
    pub elem_names: *mut c_void,
    pub elem_array: *mut c_void,
    pub stream_names: *mut c_void,
    pub stream_arrays: *mut c_void,
    pub heap_where: *mut c_void,
    pub late_probe: *mut c_void,
    pub late_joined: bool,
    pub quals_first: bool,
    pub cut_equi_only: bool,
    pub jexpr_row: bool,
    pub key_raises: bool,
    pub late_where: *mut c_void,
    pub empty_reads: u32,
    pub nmain: c_int,
    pub td_after: c_int,
    pub td_empty_none: u32,
    pub td_empty_any_row: u32,
    pub dim_empty_none: u32,
    pub dim_null_skips_fact: u32,
    pub probe_empty: u32,
    pub first_quals: *mut c_void,
    pub test_inits: *mut c_void,
}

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
    pub late_row: *mut c_void,
    pub exists_err: *mut c_void,
    pub exists_stage: c_int,
    pub joined_off: *const bool,
    pub derive_on: *const bool,
}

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
    pub kexpr: [[*mut c_void; SIFT_STAR_MAX_KEYS]; SIFT_STAR_MAX_DIMS],
    pub pay_slot: [c_int; SIFT_AGG_SERIES_DIM + 1],
    pub series_lo: *mut c_void,
    pub series_hi: *mut c_void,
    pub series_row: *mut u32,
    pub series_b: *mut CSiftAggPipeBatch,
    pub njoined: c_int,
    pub row_jexpr: bool,
    pub joined_valid: *mut bool,
    pub joined: *mut *mut c_void,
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
    pub const fn zeroed() -> Self {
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

#[cfg(feature = "host-pg")]
impl CSiftAggXElem {
    #[inline]
    pub const fn zeroed() -> Self {
        Self {
            r#fn: 0,
            attno: 0,
            r#type: 0,
            group_leaf: 0,
            image: 0,
            key: core::ptr::null_mut(),
            left: false,
            semi: false,
            vread: 0,
            ncols: 0,
            col_leaf: [0; SIFT_AGG_XELEM_COLS],
            col_type: [0; SIFT_AGG_XELEM_COLS],
            col_kind: [false; SIFT_AGG_XELEM_COLS],
            col_valid_type: [0; SIFT_AGG_XELEM_COLS],
        }
    }
}

#[cfg(feature = "host-pg")]
impl CSiftAggXTest {
    #[inline]
    pub const fn zeroed() -> Self {
        Self {
            need: 0,
            nullable: false,
            joined: false,
            stream: 0,
            doc_leaf: -1,
            dim: -1,
            ndims: 0,
            stage: -1,
            ncmps: 0,
            cmp: [CSiftAggXCmp {
                op: 0,
                elem: 0,
                outer: 0,
                outer_type: 0,
                group: 0,
            }; SIFT_AGG_XCMPS],
        }
    }
}
