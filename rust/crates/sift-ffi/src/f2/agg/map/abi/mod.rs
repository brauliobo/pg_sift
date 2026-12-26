//! Shared verified C-ABI mirrors for `src/col/f2/agg/map_preagg*.c` (`map_preagg_int.h`).
//!
//! All struct sizes and key field offsets are checked at compile time and by `scripts/check/rust-abi.py`.

pub mod ext;
pub use ext::*;

use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};

use sift_f2_agg::map_preagg::contract_emit::PlanCubeInfo;
use sift_vec::VEC_WORDS;

use crate::agg_exec_f2_ffi::{CSiftBatchSel, CSiftStrView, CSiftStrViewTail, CSiftVec};
use crate::agg1_exec_ffi::CSiftAggBudget;
use crate::f2_part_l0_ffi::zone_verdict::{SiftColPred, SiftZone};
use crate::f2c_preagg_derived_ffi::derived_abi::SiftDerivedRecord;
use crate::f2e_f2agg_ffi::agg_totals::CAggAcc;
use crate::f2e_f2agg_ffi::preagg_elem_month::{CSiftPreaggCubeDesc, SIFT_PREAGG_MAX_DIMS};
use crate::f2e_f2agg_ffi::preagg_live_ffi::CLiveGran;
use crate::f2e_f2agg_ffi::preagg_scope::{CSiftKeyDict, CSiftPreaggScopeBind};
use crate::guard::opt_slice;
use crate::r3_aex_ffi::agg_abi::{CSiftAggExt, CSiftAggScanStats, CSiftAggSpec};

#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_STAR_MAX_PAY;
pub use crate::f2::agg::consts::SIFT_AGG_XELEM_COLS;
pub use crate::f2::agg::consts::SIFT_PREAGG_MAX_DIST;
pub use crate::f2::agg::consts::SIFT_PREAGG_VQUAL_MAX_SPANS;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_AGG_MAX_KEYS;
pub const MAP_REQ_CAP: usize = SIFT_AGG_MAX_KEYS * 2 + 1;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapReqLeaf {
    pub raw_leaf: c_int,
    pub is_str: bool,
    pub month_inv: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapReqBind {
    pub dim: c_int,
    pub phys_leaf: c_int,
    pub is_month: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapAttrKey {
    pub req_idx: c_int,
    pub slot: c_int,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapDimBind {
    pub req: [CMapReqBind; MAP_REQ_CAP],
    pub req_zones: *mut *const SiftZone,
    pub req_zones_done: *mut bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapPreaggVqual {
    pub always_true: bool,
    pub _pad0: [u8; 11],
    pub leaf: c_int,
    pub _pad0b: [u8; 8],
    pub excl: [SiftColPred; 32],
    pub nexcl: c_int,
    pub _pad1: [u8; 4],
    pub dpred: [SiftColPred; 32],
    pub ndpred: c_int,
    pub nspans: c_int,
    pub lo: [i64; SIFT_PREAGG_VQUAL_MAX_SPANS],
    pub hi: [i64; SIFT_PREAGG_VQUAL_MAX_SPANS],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapElemBind {
    pub pred_dim: *mut c_int,
    pub excl_dim: [c_int; 32],
    pub dpred_dim: [c_int; 32],
    pub _pad0: [u8; 16],
    pub vq: *const CMapPreaggVqual,
    pub _pad1: [u8; 8],
    pub vq_zones: *const SiftZone,
    pub _pad2: [u8; 4],
    pub vq_month_dim: c_int,
    pub range_month_dim: c_int,
    pub range_day_only: bool,
    pub _pad3: [u8; 3],
    pub month_key_dim: c_int,
    pub _pad3b: [u8; 4],
    pub cal_stride: i64,
    pub cal_typid: u32,
    pub cal_date_source: bool,
    pub _pad4a: [u8; 27],
    pub nfdims: c_int,
    pub fdim_cube: [c_int; 16],
    pub _pad4b: [u8; 4],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapPredBind {
    pub implied: *const c_void,
    pub nf_dim: c_int,
    pub nf_want: u8,
    pub _pad1a: [u8; 27],
    pub pred_zones: *mut *const SiftZone,
    pub pred_zones_done: *mut bool,
    pub _pad1b: [u8; 16],
    pub exc: *const c_void,
    pub nexc: c_int,
    pub _pad2: [u8; 4],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapBind {
    pub usable: bool,
    pub has_dist: bool,
    pub is_per_fact: bool,
    pub pp: *const u8,
    pub derived: *mut c_void,
    pub stored: *mut c_void,
    pub stored_idx: c_int,
    pub record: *const SiftDerivedRecord,
    pub cube: c_int,
    pub nn_dim: c_int,
    pub nn_meas: c_int,
    pub scope: CSiftPreaggScopeBind,
    pub key_dim: c_int,
    pub cdim: [c_int; SIFT_AGG_XELEM_COLS],
    pub meas: *mut c_int,
    pub dist_mode: *mut u8,
    pub dist: *mut c_int,
    pub dist_str: *mut bool,
    pub dist_nn_meas: *mut c_int,
    pub dist_zones: *mut *const SiftZone,
    pub dist_zones_done: *mut bool,
    pub pbind: CMapPredBind,
    pub eb: CMapElemBind,
    pub db: CMapDimBind,
    pub bcol: c_int,
    pub bin_direct: bool,
    pub where_bin_mask: u8,
    pub bin_mask: *mut u8,
    pub enum_direct: bool,
    pub enum_where: bool,
    pub enum_nn: bool,
    pub enum_group_col: c_int,
    pub enum_dict: *const c_void,
    pub enum_where_hash: u64,
    pub enum_hash: *mut u64,
    pub dict: [CSiftKeyDict; SIFT_PREAGG_MAX_DIMS],
    pub ddict: [CSiftKeyDict; SIFT_PREAGG_MAX_DIST],
    pub cd_att_bloom: u64,
    pub cd_inputs: *const c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapStoredPartCache {
    pub stored: *mut c_void,
    pub cx: *mut c_void,
    pub derived_gen: u64,
    pub rec: SiftDerivedRecord,
    pub pb: CMapBind,
    pub usable: bool,
    pub has_budget_rej: bool,
    pub rej_part_nbytes: u64,
    pub rej_wlen: u64,
    pub rej_work: f64,
    pub rej_time_frac: f64,
    pub rej_bound_mask: u16,
    pub rej_all_blocks: bool,
    pub rej_has_dist: bool,
    pub part_gen_cached: u64,
    pub part: *const c_void,
    pub derived: *mut c_void,
    pub counts: *mut c_void,
    pub rej_cube: c_int,
    pub _pad_re: [u8; 4],
    pub row_elems_gen: u64,
    pub row_elems: f64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapJExpr {
    pub is_jexpr: bool,
    pub owned: bool,
    pub idx: c_int,
    pub pg: *mut c_void,
    pub nin: c_int,
    pub src_kind: [u8; 256],
    pub pay: [c_int; 256],
    pub out_vec: CSiftVec,
    pub _pad_out: [u8; 520],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapDimCtx {
    pub ldim: c_int,
    pub ldim_req: c_int,
    pub ldim_has_bounds: bool,
    pub ldim_min: i64,
    pub ldim_max: i64,
    pub ldim_nkeys: u32,
    pub has_mem_filter: bool,
    pub mem_leaf: c_int,
    pub mem_in_pred: c_int,
    pub mem_has_bounds: bool,
    pub mem_min: i64,
    pub mem_max: i64,
    pub mem_nkeys: u32,
    pub mem_in_vals: *mut i64,
    pub mem_in_nvals: u32,
    pub ldim_row: u32,
    pub ldim_pay_used: u32,
    pub lvec: [CSiftVec; SIFT_STAR_MAX_PAY],
    pub lvalid: [*mut u64; SIFT_STAR_MAX_PAY],
    pub kdim: c_int,
    pub kdim_elem_key: c_int,
    pub kdim_attr_key: c_int,
    pub kdim_req: c_int,
    pub kdim_row: u32,
    pub kdim_pay_used: u32,
    pub kvec: [CSiftVec; SIFT_STAR_MAX_PAY],
    pub kvalid: [*mut u64; SIFT_STAR_MAX_PAY],
    pub nreq: c_int,
    pub req: [CMapReqLeaf; MAP_REQ_CAP],
    pub nattr: c_int,
    pub attr: [CMapAttrKey; MAP_REQ_CAP],
    pub month_shifted: bool,
    pub month_in_jexpr: bool,
    pub month_unit: u32,
    pub month_derive_idx: c_int,
    pub month_jexpr_idx: c_int,
    pub month_date_slot: c_int,
    pub month_iv_pay: c_int,
    pub month_const_iv: [u8; 16],
    pub shift_data: *mut i64,
    pub shift_valid: *mut u64,
    pub shift_vec: CSiftVec,
    pub njexpr: c_int,
    pub jexpr: [CMapJExpr; SIFT_AGG_MAX_KEYS],
    pub key_jexpr: [c_int; SIFT_AGG_MAX_KEYS],
    pub nresid: c_int,
    pub _pad_resid0: [u8; 4],
    pub resid: [CMapResidExpr; SIFT_AGG_MAX_KEYS],
    pub resid_uses_elem0: bool,
    pub has_ldim_derive: bool,
    pub derive_on: [bool; 64],
    pub _pad_end: [u8; 6],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapCellPlan {
    pub cells: *mut u32,
    pub mult: *mut u32,
    pub ldim_first: *mut u32,
    pub moff: *mut u32,
    pub mrows: *mut u32,
    pub ncells: u32,
    pub reserved: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapUnEmit {
    pub _pad0: [u8; 16],
    pub pipe: *mut CMapAggPipe,
    pub _pad1: [u8; 8],
    pub obs: *mut CSiftBatchSel,
    pub ncols: c_int,
    pub nel: c_int,
    pub _pad2: [u8; 24],
    pub eused: *const bool,
    pub _pad3: [u8; 40],
    pub pgslot: *const *const c_int,
    pub _pad3b: [u8; 16],
    pub out: *mut *mut CSiftVec,
    pub out_valid: *mut *mut u64,
    pub _pad4: [u8; 8],
    pub out_data: *mut *mut c_void,
    pub _pad5: [u8; 16],
    pub eidx: *mut u32,
    pub _pad6: [u8; 16],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapAggPipe {
    pub _pad0: [u8; 8],
    pub group: *mut c_void,
    pub sink: *const c_void,
    pub _pad0b: [u8; 8],
    pub rows: *mut c_void,
    pub _pad1: [u8; 16],
    pub dim: [*const c_void; 16],
    pub found: [*const c_void; 16],
    pub _pad1b: [u8; 64],
    pub nparts: [u32; 16],
    pub _pad1c: [u8; 68],
    pub fslot: [[c_int; 8]; 16],
    pub _pad2a: [u8; 1156],
    pub r#type: *const u32,
    pub typlen: *const i16,
    pub typbyval: *const bool,
    pub _pad2b: [u8; 8],
    pub rslot: [c_int; 16],
    pub _pad2c: [u8; 64],
    pub key_slot: *const c_int,
    pub arg_slot: *const c_int,
    pub _pad3: [u8; 368],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapPullSpec {
    pub _pad0: [u8; 48],
    pub npred: c_int,
    pub pred: *const SiftColPred,
    pub _pad1: [u8; 64],
    pub router: *const c_void,
    pub _pad2: [u8; 32],
}

#[repr(C, align(64))]
#[derive(Copy, Clone, Debug)]
pub struct CMapUnRun {
    pub _pad0: [u8; 8],
    pub spec: *const CSiftAggSpec,
    pub x: *const CSiftAggExt,
    pub host: *mut c_void,
    pub table: bool,
    pub _pad1: [u8; 7],
    pub stats: *mut CSiftAggScanStats,
    pub vet_heap: *mut c_void,
    pub vet_rest: [u8; 72],
    pub vis: [u8; 152],
    pub _pad2a: [u8; 16],
    pub star: *mut c_void,
    pub _pad2b: [u8; 80],
    pub pipe: *mut CMapAggPipe,
    pub _pad3a: [u8; 8888],
    pub ncols: c_int,
    pub _pad3b: [u8; 4],
    pub cols: *mut CMapUnCol,
    pub _pad3c: [u8; 4],
    pub nel: c_int,
    pub _pad4a: [u8; 24],
    pub st: [CMapUnStream; 4],
    pub _pad4b: [u8; 2114],
    pub where_preds: bool,
    pub where_empty: bool,
    pub _pad4c: [u8; 4],
    pub vqual_exact: *mut c_void,
    pub _pad4d: [u8; 2144],
    pub eev: *mut c_void,
    pub _pad4e: [u8; 28528],
    pub em: CMapUnEmit,
    pub _pad5: [u8; 40],
    pub ps: CMapPullSpec,
    pub _pad6: [u8; 3328],
    pub budget: *mut c_void,
    pub _pad7a: [u8; 2320],
    pub scope_col: c_int,
    pub _pad7b: [u8; 132],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapPreagg {
    pub u: *mut CMapUnRun,
    pub stored_granules: bool,
    pub spec: *const CSiftAggSpec,
    pub dims: u64,
    pub fonly: u64,
    pub eev: *mut c_void,
    pub mapped_eev: *mut c_void,
    pub mapped_eev_cols: u64,
    pub list_ext: *mut CMapTwoExtPlan,
    pub list_bind: CMapListBindCtx,
    pub validation_mem: [u8; 112],
    pub cur_derived: *mut c_void,
    pub layout_mapped: bool,
    pub _pad0a: u8,
    pub layout_outputs: [i16; 2],
    pub _pad0b: [u8; 2],
    pub nn_col: c_int,
    pub has_count_rows: bool,
    pub rows_tag: u64,
    pub range_dim: c_int,
    pub range_leaf: c_int,
    pub month_key_idx: c_int,
    pub month_leaf: c_int,
    pub fdims: [CMapFilterDim; 16],
    pub nfdims: c_int,
    pub _pad1a: [u8; 4],
    pub cal_stride: i64,
    pub cal_typid: u32,
    pub cal_date_source: bool,
    pub use_vq_cells: bool,
    pub use_month_cells: bool,
    pub has_const_month: bool,
    pub const_month: i64,
    pub has_period_row: bool,
    pub period_row: u32,
    pub scope_mult: u32,
    pub rpay: [c_int; SIFT_AGG_MAX_KEYS],
    pub dist_rpay: [c_int; SIFT_AGG_MAX_KEYS],
    pub _pad2: [u8; 4],
    pub rvec: [CSiftVec; SIFT_AGG_MAX_KEYS],
    pub rvalid: [*mut u64; SIFT_AGG_MAX_KEYS],
    pub keyvec: *mut *mut CSiftVec,
    pub argvec: *mut *mut CSiftVec,
    pub psets: *mut c_void,
    pub match_rows: *mut u32,
    pub match_cap: u32,
    pub ev: [CSiftVec; SIFT_AGG_XELEM_COLS],
    pub dv: CSiftVec,
    pub dvals: *mut i64,
    pub dist_aggs: *mut c_int,
    pub dist_seen: *mut bool,
    pub dvals_cap: u32,
    pub keep: [u64; VEC_WORDS + 1],
    pub acc: *mut CAggAcc,
    pub pcx: *mut c_void,
    pub bcx: *mut c_void,
    pub payload_cx: *mut c_void,
    pub gcx: *mut c_void,
    pub part_gen: u64,
    pub part_bound: bool,
    pub part_exc_loaded: bool,
    pub _pad_zc: [u8; 6],
    pub zone_cache: [*const SiftZone; 2],
    pub zone_cache_leaf: [c_int; 2],
    pub zone_cache_loaded: [bool; 2],
    pub bound: bool,
    pub emb_checked: bool,
    pub emb_unusable: bool,
    pub preds_checked: bool,
    pub _pad3a: [u8; 2],
    pub dict_gen: u64,
    pub bound_record: SiftDerivedRecord,
    pub layout: CMapBindLayout,
    pub part_preds: CMapPredBind,
    pub pb: CMapBind,
    pub part_cache: *mut CMapStoredPartCache,
    pub part_cache_n: c_int,
    pub cur_cache: *mut CMapStoredPartCache,
    pub members_read: u64,
    pub member_rows_read: u64,
    pub stored: *mut c_void,
    pub lazy_stored: *mut c_void,
    pub stored_rejected_mask: u64,
    pub part_rejected_mask: u64,
    pub permanent_no_cube: bool,
    pub part_no_cube: bool,
    pub dim_ctx: CMapDimCtx,
    pub req_const_null: [bool; MAP_REQ_CAP],
    pub req_const_val: [i64; MAP_REQ_CAP],
    pub span_lo: [i64; SIFT_PREAGG_VQUAL_MAX_SPANS],
    pub span_hi: [i64; SIFT_PREAGG_VQUAL_MAX_SPANS],
    pub misses: [u8; 200],
}

/// C-ABI mirror of `MapCombineSpan` (`src/col/f2/agg/map_preagg_int.h`, size 3320).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapCombineSpan {
    pub pb: CMapBind,
    pub record: SiftDerivedRecord,
    pub gran: CLiveGran,
    pub plan: CMapCellPlan,
    pub match_rows: *mut u32,
    pub nmatch: u32,
    pub has_record: bool,
    pub pruned: bool,
    pub need_live: bool,
    pub whole: bool,
    pub done: bool,
    pub has_plan: bool,
    pub use_vq_cells: bool,
    pub use_month_cells: bool,
    pub has_const_month: bool,
    pub _pad0: [u8; 3],
    pub const_month: i64,
}

const _: () = {
    assert!(size_of::<CMapReqLeaf>() == 8);
    assert!(size_of::<CMapReqBind>() == 12);
    assert!(size_of::<CMapDimBind>() == 800);
    assert!(size_of::<CMapPreaggVqual>() == 2600);
    assert!(offset_of!(CMapPreaggVqual, leaf) == 12);
    assert!(offset_of!(CMapPreaggVqual, excl) == 24);
    assert!(offset_of!(CMapPreaggVqual, nexcl) == 1048);
    assert!(offset_of!(CMapPreaggVqual, dpred) == 1056);
    assert!(offset_of!(CMapPreaggVqual, ndpred) == 2080);
    assert!(offset_of!(CMapPreaggVqual, nspans) == 2084);
    assert!(size_of::<CMapElemBind>() == 440);
    assert!(offset_of!(CMapElemBind, vq) == 280);
    assert!(offset_of!(CMapElemBind, range_day_only) == 316);
    assert!(offset_of!(CMapElemBind, month_key_dim) == 320);
    assert!(offset_of!(CMapElemBind, cal_stride) == 328);
    assert!(offset_of!(CMapElemBind, cal_typid) == 336);
    assert!(offset_of!(CMapElemBind, cal_date_source) == 340);
    assert!(offset_of!(CMapElemBind, nfdims) == 368);
    assert!(offset_of!(CMapElemBind, fdim_cube) == 372);
    assert!(size_of::<CMapPredBind>() == 88);
    assert!(offset_of!(CMapPredBind, implied) == 0);
    assert!(offset_of!(CMapPredBind, nf_dim) == 8);
    assert!(offset_of!(CMapPredBind, nf_want) == 12);
    assert!(offset_of!(CMapPredBind, pred_zones) == 40);
    assert!(offset_of!(CMapPredBind, pred_zones_done) == 48);
    assert!(offset_of!(CMapPredBind, exc) == 72);
    assert!(offset_of!(CMapPredBind, nexc) == 80);
    assert!(size_of::<CMapBind>() == 2752);
    assert!(offset_of!(CMapBind, bcol) == 1536);
    assert!(offset_of!(CMapBind, dict) == 1584);
    assert!(size_of::<CMapStoredPartCache>() == 3264);
    assert!(offset_of!(CMapStoredPartCache, pb) == 408);
    assert!(offset_of!(CMapStoredPartCache, rej_cube) == 3240);
    assert!(offset_of!(CMapStoredPartCache, row_elems_gen) == 3248);
    assert!(offset_of!(CMapStoredPartCache, row_elems) == 3256);
    assert!(size_of::<CMapJExpr>() == 1888);
    assert!(size_of::<CMapDimCtx>() == 105960);
    assert!(offset_of!(CMapDimCtx, nreq) == 2432);
    assert!(offset_of!(CMapDimCtx, jexpr) == 3608);
    assert!(offset_of!(CMapDimCtx, resid) == 64160);
    assert!(offset_of!(CMapDimCtx, resid_uses_elem0) == 105888);
    assert!(offset_of!(CMapDimCtx, has_ldim_derive) == 105889);
    assert!(size_of::<CMapCellPlan>() == 56);
    assert!(size_of::<CMapUnEmit>() == 216);
    assert!(offset_of!(CMapUnEmit, pgslot) == 120);
    assert!(size_of::<CMapAggPipe>() == 2720);
    assert!(offset_of!(CMapAggPipe, sink) == 16);
    assert!(offset_of!(CMapAggPipe, rows) == 32);
    assert!(offset_of!(CMapAggPipe, dim) == 56);
    assert!(offset_of!(CMapAggPipe, found) == 184);
    assert!(offset_of!(CMapAggPipe, nparts) == 376);
    assert!(offset_of!(CMapAggPipe, fslot) == 508);
    assert!(offset_of!(CMapAggPipe, r#type) == 2176);
    assert!(offset_of!(CMapAggPipe, typlen) == 2184);
    assert!(offset_of!(CMapAggPipe, typbyval) == 2192);
    assert!(offset_of!(CMapAggPipe, rslot) == 2208);
    assert!(offset_of!(CMapAggPipe, key_slot) == 2336);
    assert!(offset_of!(CMapAggPipe, arg_slot) == 2344);
    assert!(size_of::<CMapPullSpec>() == 168);
    assert!(offset_of!(CMapPullSpec, npred) == 48);
    assert!(offset_of!(CMapPullSpec, pred) == 56);
    assert!(offset_of!(CMapPullSpec, router) == 128);
    assert!(size_of::<CMapUnRun>() == 49280);
    assert!(offset_of!(CMapUnRun, spec) == 8);
    assert!(offset_of!(CMapUnRun, x) == 16);
    assert!(offset_of!(CMapUnRun, host) == 24);
    assert!(offset_of!(CMapUnRun, table) == 32);
    assert!(offset_of!(CMapUnRun, stats) == 40);
    assert!(offset_of!(CMapUnRun, vet_heap) == 48);
    assert!(offset_of!(CMapUnRun, vis) == 128);
    assert!(offset_of!(CMapUnRun, star) == 296);
    assert!(offset_of!(CMapUnRun, pipe) == 384);
    assert!(offset_of!(CMapUnRun, ncols) == 9280);
    assert!(offset_of!(CMapUnRun, cols) == 9288);
    assert!(offset_of!(CMapUnRun, nel) == 9300);
    assert!(offset_of!(CMapUnRun, st) == 9328);
    assert!(offset_of!(CMapUnRun, where_preds) == 12370);
    assert!(offset_of!(CMapUnRun, where_empty) == 12371);
    assert!(offset_of!(CMapUnRun, vqual_exact) == 12376);
    assert!(offset_of!(CMapUnRun, eev) == 14528);
    assert!(offset_of!(CMapUnRun, em) == 43064);
    assert!(offset_of!(CMapUnRun, ps) == 43320);
    assert!(offset_of!(CMapUnRun, budget) == 46816);
    assert!(offset_of!(CMapUnRun, scope_col) == 49144);
    assert!(size_of::<CMapPreagg>() == 122560);
    assert!(offset_of!(CMapPreagg, list_bind) == 72);
    assert!(offset_of!(CMapPreagg, validation_mem) == 144);
    assert!(offset_of!(CMapPreagg, cur_derived) == 256);
    assert!(offset_of!(CMapPreagg, layout_mapped) == 264);
    assert!(offset_of!(CMapPreagg, layout_outputs) == 266);
    assert!(offset_of!(CMapPreagg, nn_col) == 272);
    assert!(offset_of!(CMapPreagg, fdims) == 304);
    assert!(offset_of!(CMapPreagg, nfdims) == 560);
    assert!(offset_of!(CMapPreagg, cal_stride) == 568);
    assert!(offset_of!(CMapPreagg, cal_typid) == 576);
    assert!(offset_of!(CMapPreagg, cal_date_source) == 580);
    assert!(offset_of!(CMapPreagg, use_vq_cells) == 581);
    assert!(offset_of!(CMapPreagg, part_gen) == 4632);
    assert!(offset_of!(CMapPreagg, bound) == 4674);
    assert!(offset_of!(CMapPreagg, emb_checked) == 4675);
    assert!(offset_of!(CMapPreagg, emb_unusable) == 4676);
    assert!(offset_of!(CMapPreagg, preds_checked) == 4677);
    assert!(offset_of!(CMapPreagg, dict_gen) == 4680);
    assert!(offset_of!(CMapPreagg, bound_record) == 4688);
    assert!(offset_of!(CMapPreagg, layout) == 5072);
    assert!(offset_of!(CMapPreagg, part_preds) == 12376);
    assert!(offset_of!(CMapPreagg, pb) == 12464);
    assert!(offset_of!(CMapPreagg, members_read) == 15240);
    assert!(offset_of!(CMapPreagg, member_rows_read) == 15248);
    assert!(offset_of!(CMapPreagg, dim_ctx) == 15296);
    assert!(offset_of!(CMapPreagg, span_lo) == 121848);
    assert!(offset_of!(CMapPreagg, misses) == 122360);
    assert!(size_of::<CMapCombineSpan>() == 3320);
    assert!(offset_of!(CMapCombineSpan, record) == 2752);
    assert!(offset_of!(CMapCombineSpan, gran) == 3136);
    assert!(offset_of!(CMapCombineSpan, plan) == 3232);
    assert!(offset_of!(CMapCombineSpan, match_rows) == 3288);
    assert!(offset_of!(CMapCombineSpan, const_month) == 3312);
};

#[inline]
pub(crate) fn cube_info(cd: &CSiftPreaggCubeDesc) -> PlanCubeInfo<'_> {
    PlanCubeInfo {
        flags: cd.flags,
        ndims: cd.ndims as usize,
        nmeasures: cd.nmeasures as usize,
        ndistinct: cd.ndistinct as usize,
        bin_meas: cd.bin_meas,
        dim_leaf: &cd.dim_leaf,
        dim_kind: &cd.dim_kind,
        meas_leaf: &cd.meas_leaf,
        meas_kind: &cd.meas_kind,
        dist_leaf: &cd.dist_leaf,
    }
}

/// Builds a `CSiftStrView` referencing `p[..len]` (inline when `len <= 12`).
///
/// # Safety
/// When `len > 0` and `!p.is_null()`, `p` must point to at least `len` readable bytes
/// that outlive the returned view if `len > 12`.
#[inline]
pub(crate) unsafe fn make_str_view(p: *const u8, len: u32) -> CSiftStrView {
    let mut prefix = [0u8; 4];
    let n = len as usize;
    if n > 0 && !p.is_null() {
        // SAFETY: `p` covers `n` readable bytes.
        let s = unsafe { opt_slice(p, n) };
        let k = n.min(4);
        prefix[..k].copy_from_slice(&s[..k]);
        if n <= 12 {
            let mut tail = [0u8; 8];
            if n > 4 {
                tail[..n - 4].copy_from_slice(&s[4..n]);
            }
            return CSiftStrView {
                len,
                prefix,
                u: CSiftStrViewTail { tail },
            };
        }
        return CSiftStrView {
            len,
            prefix,
            u: CSiftStrViewTail {
                ptr: p.cast::<c_char>(),
            },
        };
    }
    CSiftStrView::empty()
}

/// Pure Rust equivalent of `sift_agg_budget_try_reserve` (`src/agg/budget.h`).
///
/// # Safety
/// `b` is null or points to a valid mutable `CSiftAggBudget`.
#[inline]
pub(crate) unsafe fn budget_try_reserve(b: *mut c_void, comp: usize, bytes: u64) -> bool {
    if b.is_null() || bytes == 0 {
        return true;
    }
    // SAFETY: `b` checked non-null; caller guarantees valid `CSiftAggBudget`.
    let br = unsafe { &mut *b.cast::<CSiftAggBudget>() };
    if br.total != u64::MAX && (bytes > br.total || br.reserved > br.total - bytes) {
        return false;
    }
    br.comp_cur[comp] += bytes;
    br.reserved += bytes;
    if br.comp_cur[comp] > br.comp_peak[comp] {
        br.comp_peak[comp] = br.comp_cur[comp];
    }
    if br.reserved > br.peak_total {
        br.peak_total = br.reserved;
    }
    true
}

/// Pure Rust equivalent of `sift_agg_budget_release` (`src/agg/budget.h`).
///
/// # Safety
/// `b` is null or points to a valid mutable `CSiftAggBudget`.
#[inline]
pub(crate) unsafe fn budget_release(b: *mut c_void, comp: usize, bytes: u64) {
    if b.is_null() || bytes == 0 {
        return;
    }
    // SAFETY: `b` checked non-null; caller guarantees valid `CSiftAggBudget`.
    let br = unsafe { &mut *b.cast::<CSiftAggBudget>() };
    let drop = bytes.min(br.comp_cur[comp]);
    br.comp_cur[comp] -= drop;
    br.reserved = br.reserved.saturating_sub(drop);
}

/// Pure Rust equivalent of `sift_agg_preagg_zone_const` (`src/col/f2/agg/preagg_dist.h`).
#[inline]
pub(crate) const fn zone_const(z: &SiftZone, nrows: u32) -> Option<i64> {
    if z.nnull == nrows {
        None
    } else {
        Some(z.min_bits as i64)
    }
}
