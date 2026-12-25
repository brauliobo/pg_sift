//! C-ABI layout mirrors and pure inline helpers for two-level preagg execution.
#![allow(missing_debug_implementations)]

use core::ffi::{c_char, c_int, c_void};
use core::mem::{align_of, offset_of, size_of};

use crate::agg_exec_f2_ffi::CSiftVec;
use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::agg2_planner_ffi::star_abi::CSiftStarDim;
use crate::f2_part_l0_ffi::zone_verdict::SiftColPred;
use crate::f2c_preagg_derived_ffi::derived_abi::{SiftDerivedLedger, SiftDerivedRecord};
use crate::f2c_preagg_derived_ffi::lookup_deps::SiftDerivedListPart;
use crate::f2d_storage_ffi::hybrid_ops_ffi::CSiftZone;
use crate::f2e_f2agg_ffi::agg_totals::CAggAcc;
use crate::f2e_f2agg_ffi::preagg_dist::{CSiftPreaggElemBind, CSiftPreaggFilterDim};
use crate::f2e_f2agg_ffi::preagg_elem::CSiftPreaggPredBind;
use crate::f2e_f2agg_ffi::preagg_elem_month::{
    CSiftF2GranOffer, CSiftPreaggCubeDesc, CSiftPreaggMonthPlan, SIFT_PREAGG_MAX_DIMS,
};
use crate::f2e_f2agg_ffi::preagg_scope::CSiftKeyDict;
use crate::f2e_f2agg_ffi::preagg_source_preds::CSiftPreaggBindLayout;
use crate::r3_aex_ffi::agg_abi::{CSiftAggExt, CSiftAggScanStats, CSiftAggSpec};
use crate::r3_aex_ffi::c_bridges::CSiftTwoGranCov;
use crate::r3_aex_ffi::group_abi::CSiftMemTracker;
use crate::r3_f2_pc_ffi::preagg_v2_wire::{CPreaggGran, CPreaggPart};
use sift_abi::HostMemCtx;

pub const TWO_MAX_KEYS: usize = 32;
pub const TWO_MAX_COLS: usize = 256;
pub const TWO_STAR_MAX_KEYS: usize = 8;
pub const TWO_STAR_MAX_DIMS: usize = 16;
pub const TWO_STAR_MAX_PAY: usize = 16;
pub const TWO_MAX_AGGS: usize = 64;
pub const TWO_XELEM_COLS: usize = 16;
pub const TWO_MAX_DIST: usize = 8;
pub const TWO_MAX_MEAS: usize = 16;
pub const TWO_MAX_CUBES: usize = 48;
pub const TWO_VEC_LEN: usize = 2048;
pub const TWO_VEC_WORDS: usize = 32;
pub const TWO_DIST_BINS: usize = 6;
pub const TWO_EXT_MAGIC: u32 = 0x5457_4F32;

pub const TWO_KEY_ELEM: u8 = 1;
pub const TWO_KEY_RDIM_PAY: u8 = 2;
pub const TWO_KEY_MONTH: u8 = 3;
pub const TWO_KEY_SHIFTED_MONTH: u8 = 4;
pub const TWO_KEY_ATTR: u8 = 5;
pub const TWO_KEY_DIM: u8 = 6;
pub const TWO_KEY_JEXPR: u8 = 7;
pub const TWO_KEY_DERIVE: u8 = 8;
pub const TWO_KEY_CONST: u8 = 9;
pub const TWO_KEY_SPINE: u8 = 10;

pub const TWO_PREAGG_PART: u32 = 0;
pub const TWO_PREAGG_GRANULE: u32 = 1;
pub const TWO_PPASS_NONE: u32 = 0;
pub const TWO_PPASS_FULL: u32 = 1;
pub const TWO_GDESC_HAS_PREAGG: u16 = 0x2;
pub const TWO_SEC_DERIVED_LIST: u16 = 0x210;
pub const TWO_SEC_VARIANT_EXC: u16 = 0x111;
pub const TWO_DERIVED_BASE_DICT_REF: u32 = 0x8;
pub const TWO_DERIVED_BATCH_CD: u32 = 0x1000;
pub const TWO_DERIVED_BATCH_DV: u32 = 0x100;
pub const TWO_DERIVED_PART_PARTIALS: u32 = 0x800;
pub const TWO_DERIVED_GRANULE_PAYLOAD: u32 = 0x10;
pub const TWO_DERIVED_LOOKUP_STAMPS: u32 = 0x200;
pub const TWO_DERIVED_PAYLOAD_SLICE: u32 = 0x2000;
pub const TWO_DERIVED_UNSETTLED_DV: u32 = 0x40;
pub const TWO_DERIVED_GRANULE_LINKS: u8 = 3;
pub const TWO_DERIVED_PART_ID: u32 = 1;

pub const TWO_MUNIT_MONTH: u32 = 0;
pub const TWO_MUNIT_DAY: u32 = 3;
pub const TWO_DATEBIN_MONTH: i64 = -1;
pub const TWO_PDIM_DATE_DAY: u8 = 12;
pub const TWO_COLT_DATE: u8 = 10;
pub const TWO_COLK_SCALAR: u8 = 1;
pub const TWO_PAG_DIST_LIST_MAX: u32 = 64;
pub const TWO_PAG_DIST_PACKED_MAX: u32 = 8192;
pub const TWO_PDIST_MODE_MASK: u8 = 0x0F;
pub const TWO_PDIST_EMPTY: u8 = 0;
pub const TWO_MEM_INIT_BLOCK: u64 = 8192;
pub const TWO_DIST_SRC_NONE: u8 = 0;
pub const TWO_DIST_SRC_DIM: u8 = 1;
pub const TWO_DIST_SRC_LIST: u8 = 3;
pub const TWO_SAGG_J_INNER_EQUI: u32 = 1;
pub const TWO_SAGG_J_SEMI_EQUI: u32 = 3;
pub const TWO_SAGG_J_RANGE_SMALL: u32 = 5;
pub const TWO_SAGG_C_NONE: u32 = 0;
pub const TWO_SAGG_C_I32: u32 = 1;
pub const TWO_SAGG_C_I64: u32 = 2;
pub const TWO_SAGG_C_F64: u32 = 3;
pub const TWO_SAGG_C_BOOL: u32 = 4;
pub const TWO_SAGG_C_TEXT: u32 = 5;
pub const TWO_SAGG_SRC_ATTR: u32 = 0;
pub const TWO_SAGG_SRC_DIM: u32 = 1;
pub const TWO_SAGG_SRC_ELEM: u32 = 2;
pub const TWO_AGGA_SUM_F64_ROW: u8 = 6;
pub const TWO_DICT_KIND_STR: u8 = 0;
pub const TWO_F24_CUBE_FAMILY_META: u64 = 1u64 << 43;
pub const TWO_CFAM_CAL_DAY: u16 = 1 << 0;
pub const TWO_CFAM_CAL_MONTH: u16 = 1 << 2;

pub const TWO_PG_BOOLOID: u32 = 16;
pub const TWO_PG_INT8OID: u32 = 20;
pub const TWO_PG_INT2OID: u32 = 21;
pub const TWO_PG_INT4OID: u32 = 23;
pub const TWO_PG_TEXTOID: u32 = 25;
pub const TWO_PG_FLOAT4OID: u32 = 700;
pub const TWO_PG_FLOAT8OID: u32 = 701;
pub const TWO_PG_VARCHAROID: u32 = 1043;
pub const TWO_PG_DATEOID: u32 = 1082;
pub const TWO_PG_TIMESTAMPOID: u32 = 1114;
pub const TWO_PG_TIMESTAMPTZOID: u32 = 1184;
pub const TWO_PG_NUMERICOID: u32 = 1700;
pub const TWO_PG_DEFAULT_COLL: u32 = 100;
pub const TWO_PG_C_COLL: u32 = 950;
pub const TWO_PG_BLCKSZ: u64 = 8192;
pub const TWO_PG_MAX_ALLOC: u64 = 0x3FFF_FFFF;

pub const TWO_SVEC_BOOL: u32 = 0;
pub const TWO_SVEC_I32: u32 = 1;
pub const TWO_SVEC_I64: u32 = 2;
pub const TWO_SVEC_F64: u32 = 3;
pub const TWO_SVEC_STRVIEW: u32 = 7;
pub const TWO_SVEC_DATUM: u32 = 10;

pub const TWO_PAG_HAS_DIM_NULLS_ZERO: u32 = 0x20;
pub const TWO_PAG_HAS_DIM_NULLS_ANY: u32 = 0x40;
pub const TWO_PAG_NULLS_HAS_ZERO: u16 = 0x8000;
pub const TWO_PAG_NULLS_OVERFLOW: u16 = 0x7FFF;
pub const TWO_ZONE_KEY_EXACT: u32 = 0x80;
pub const TWO_ZONE_KEY_ALL_PRESENT: u32 = 0x4;

pub const TWO_PAG_WIRE_SOA: u32 = 4;
pub const TWO_PREAGG_DEAD_MAX: usize = 1228;
pub const TWO_COLOP_ISNULL: u32 = 9;
pub const TWO_COLOP_NOTNULL: u32 = 10;
pub const TWO_SAGG_SUM: u32 = 2;
pub const TWO_SAGG_AVG: u32 = 3;
pub const TWO_SAGG_MIN: u32 = 4;
pub const TWO_SAGG_MAX: u32 = 5;
pub const TWO_SAGG_BOOL_OR: u32 = 14;
pub const TWO_SAGG_BOOL_AND: u32 = 15;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CInterval {
    pub time: i64,
    pub day: i32,
    pub month: i32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMemoryContextCallback {
    pub func: Option<unsafe extern "C" fn(*mut c_void)>,
    pub arg: *mut c_void,
    pub next: *mut CMemoryContextCallback,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTwoReqAttr {
    pub raw_leaf: c_int,
    pub is_str: bool,
    pub _pad: [u8; 3],
    pub typid: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTwoJExpr {
    pub is_jexpr: bool,
    pub pg_owned: bool,
    pub _pad0: [u8; 2],
    pub idx: c_int,
    pub pg: *mut c_void,
    pub nin: c_int,
    pub in_dim: [c_int; TWO_MAX_COLS],
    pub in_idx: [c_int; TWO_MAX_COLS],
    pub in_typid: [u32; TWO_MAX_COLS],
    pub _pad1: [u8; 4],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTwoLookupKey {
    pub dim: c_int,
    pub zleaf: c_int,
    pub zones: *const CSiftZone,
    pub zones_done: bool,
    pub _pad: [u8; 7],
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct CTwoPartBind {
    pub next: *mut CTwoPartBind,
    pub cov_miss: c_int,
    pub _pad0: [u8; 4],
    pub score: f64,
    pub usable: bool,
    pub is_list: bool,
    pub elem_only: bool,
    pub has_dist: bool,
    pub reads_lookup: bool,
    pub _pad1: [u8; 3],
    pub derived: *mut SiftDerivedListPart,
    pub stored: *mut CSiftPreaggStored,
    pub record: *const SiftDerivedRecord,
    pub pp: *const CPreaggPart,
    pub cube: c_int,
    pub key_dim: c_int,
    pub cdim: [c_int; TWO_XELEM_COLS],
    pub gran_nn_mask: u64,
    pub nn_check_cube: c_int,
    pub nn_check_dim_mask: u16,
    pub _pad2: [u8; 2],
    pub nn_meas: c_int,
    pub attr_dim: [c_int; TWO_MAX_KEYS],
    pub attr_zleaf: [c_int; TWO_MAX_KEYS],
    pub _pad3: [u8; 4],
    pub attr_zones: [*const CSiftZone; TWO_MAX_KEYS],
    pub attr_zones_done: [bool; TWO_MAX_KEYS],
    pub spine_attr_dim: [c_int; TWO_STAR_MAX_KEYS],
    pub spine_attr_zleaf: [c_int; TWO_STAR_MAX_KEYS],
    pub spine_attr_zones: [*const CSiftZone; TWO_STAR_MAX_KEYS],
    pub spine_attr_zones_done: [bool; TWO_STAR_MAX_KEYS],
    pub jattr_dim: [c_int; TWO_MAX_KEYS * 2],
    pub jattr_zleaf: [c_int; TWO_MAX_KEYS * 2],
    pub jattr_zones: [*const CSiftZone; TWO_MAX_KEYS * 2],
    pub jattr_zones_done: [bool; TWO_MAX_KEYS * 2],
    pub lookup: [CTwoLookupKey; TWO_STAR_MAX_DIMS],
    pub entity_key: CTwoLookupKey,
    pub mapped_zleaf: c_int,
    pub _pad4: [u8; 4],
    pub mapped_zones: *const CSiftZone,
    pub mapped_zones_done: bool,
    pub enum_used: bool,
    pub _pad5: [u8; 6],
    pub enum_hash: [u64; TWO_MAX_AGGS],
    pub comp_cube: c_int,
    pub comp_filter_dim: c_int,
    pub comp_nn_meas: c_int,
    pub comp_dim_map: [c_int; SIFT_PREAGG_MAX_DIMS],
    pub comp_is_str: bool,
    pub _pad6: [u8; 3],
    pub filter_code: [i64; TWO_MAX_AGGS],
    pub meas: [c_int; TWO_MAX_AGGS],
    pub dist_mode: [u8; TWO_MAX_AGGS],
    pub dist: [c_int; TWO_MAX_AGGS],
    pub dist_str: [bool; TWO_MAX_AGGS],
    pub bin_mask: [u8; TWO_MAX_AGGS],
    pub dist_zones: [*const CSiftZone; TWO_MAX_AGGS],
    pub dist_zones_done: [bool; TWO_MAX_AGGS],
    pub pbind: CSiftPreaggPredBind,
    pub eb: CSiftPreaggElemBind,
    pub dict: [CSiftKeyDict; SIFT_PREAGG_MAX_DIMS],
    pub ddict: [CSiftKeyDict; TWO_MAX_DIST],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTwoCompIndex {
    pub cd: *const CSiftPreaggCubeDesc,
    pub gran: *const CPreaggGran,
    pub mask: u32,
    pub _pad: u32,
    pub slots: *mut i32,
}

#[repr(C, align(16))]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTwoKeyValue {
    pub words: [u64; 2],
}

#[repr(C, align(16))]
#[derive(Copy, Clone, Debug)]
pub struct CTwoSpineProbeEntry {
    pub hash: u64,
    pub valid: u32,
    pub off: u32,
    pub count: u32,
    pub used: bool,
    pub _pad: [u8; 11],
    pub vals: [CTwoKeyValue; TWO_STAR_MAX_KEYS],
}

#[repr(C, align(16))]
#[derive(Copy, Clone)]
pub struct CTwoSpineState {
    pub hash: *mut c_void,
    pub probe_slot: *mut c_void,
    pub spine_cx: *mut c_void,
    pub spine_expr: [*mut c_void; TWO_MAX_KEYS],
    pub lookup_leaf: [c_int; TWO_STAR_MAX_DIMS],
    pub lookup_expand: u32,
    pub _pad0: u32,
    pub entity_star: *const CSiftStarDim,
    pub entity_raw_leaf: c_int,
    pub attr_raw_leaf: [c_int; TWO_MAX_KEYS],
    pub spine_attr_raw_leaf: [c_int; TWO_STAR_MAX_KEYS],
    pub filter_is_str: [bool; TWO_MAX_AGGS],
    pub _pad1: [u8; 4],
    pub filter_str: [*const c_char; TWO_MAX_AGGS],
    pub filter_len: [u32; TWO_MAX_AGGS],
    pub filter_int: [i64; TWO_MAX_AGGS],
    pub batch_cx: *mut HostMemCtx,
    pub _pad2: [u8; 8],
    pub const_key: [CTwoKeyValue; TWO_MAX_KEYS],
    pub const_valid: u32,
    pub njexpr: c_int,
    pub jexpr: [CTwoJExpr; TWO_MAX_KEYS],
    pub key_jexpr: [c_int; TWO_MAX_KEYS],
    pub spine_jexpr: [c_int; TWO_STAR_MAX_KEYS],
    pub njattr: c_int,
    pub jattr: [CTwoReqAttr; TWO_MAX_KEYS * 2],
    pub spine_depends_expand: bool,
    pub spine_cache_ok: bool,
    pub spine_key_type: [u8; TWO_STAR_MAX_KEYS],
    pub _pad3: [u8; 2],
    pub probe_cache_cx: *mut HostMemCtx,
    pub probe_cache: *mut CTwoSpineProbeEntry,
    pub probe_rows: *mut i64,
    pub probe_rows_n: u32,
    pub probe_rows_cap: u32,
    pub _pad4: [u8; 8],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTwoPullProgress {
    pub grans0: u64,
    pub used_fallback: bool,
    pub gran_bailed: bool,
    pub _pad: [u8; 6],
}

#[repr(C, align(16))]
#[derive(Copy, Clone)]
pub struct CTwoPreaggCtx {
    pub served: *mut c_void,
    pub u: *mut CTwoUnRun,
    pub outer_spec: *const CSiftAggSpec,
    pub outer_group: *mut c_void,
    pub plan: *const CSiftTwoCellsPlan,
    pub ext: *const CSiftTwoExtPlan,
    pub inner_spec: *const CSiftAggSpec,
    pub eev: *mut c_void,
    pub eev_cols: u64,
    pub range_dim: c_int,
    pub range_leaf: c_int,
    pub month_leaf: c_int,
    pub _pad0: [u8; 4],
    pub cal_stride: i64,
    pub cal_typid: u32,
    pub cal_date_source: bool,
    pub use_vq_cells: bool,
    pub use_month_cells: bool,
    pub has_const_month: bool,
    pub const_month: i64,
    pub has_period_row: bool,
    pub _pad1: [u8; 3],
    pub period_row: u32,
    pub lookup_row: [u32; TWO_STAR_MAX_DIMS],
    pub lookup_dim_mult: [u32; TWO_STAR_MAX_DIMS],
    pub fdims: [CSiftPreaggFilterDim; TWO_STAR_MAX_DIMS],
    pub nfdims: c_int,
    pub _pad2: [u8; 4],
    pub lookup_mult: u64,
    pub rpay: [c_int; TWO_MAX_KEYS],
    pub rvec: [CSiftVec; TWO_MAX_KEYS],
    pub rvalid: [*mut u64; TWO_MAX_KEYS],
    pub psets: *mut c_void,
    pub match_rows: *mut u32,
    pub match_cap: u32,
    pub _pad3: [u8; 4],
    pub ev: [CSiftVec; TWO_XELEM_COLS],
    pub kv_buf: [CSiftVec; TWO_MAX_KEYS],
    pub keyvec: [*mut CSiftVec; TWO_MAX_KEYS],
    pub dv: CSiftVec,
    pub argvec: *mut *mut CSiftVec,
    pub dvals: *mut i64,
    pub dvals_cap: u32,
    pub _pad4: [u8; 4],
    pub acc: *mut CAggAcc,
    pub pcx: *mut HostMemCtx,
    pub part_cx: *mut HostMemCtx,
    pub payload_cx: *mut HostMemCtx,
    pub validation_mem: CSiftMemTracker,
    pub gcx: *mut HostMemCtx,
    pub gran_scratch_cx: *mut HostMemCtx,
    pub star_in: *mut c_void,
    pub batch: *mut c_void,
    pub shared: *mut c_void,
    pub part_gen: u64,
    pub bound: bool,
    pub _pad5: [u8; 7],
    pub exceptions: *const c_void,
    pub nexceptions: c_int,
    pub _pad6: [u8; 4],
    pub bound_record: SiftDerivedRecord,
    pub layout: CSiftPreaggBindLayout,
    pub dict_gen: u64,
    pub layout_mapped: bool,
    pub _pad7: [u8; 1],
    pub layout_outputs: [i16; 2],
    pub _pad8: [u8; 2],
    pub pb: CTwoPartBind,
    pub derived_cubes: *mut CTwoPartBind,
    pub stored: *mut c_void,
    pub stored_shared: bool,
    pub _pad9: [u8; 7],
    pub stored_rejected_mask: u64,
    pub permanent_no_cube: bool,
    pub gran_data_rejected: bool,
    pub _pad10: [u8; 6],
    pub progress: CTwoPullProgress,
    pub allow_partial_month: bool,
    pub gran_partial: bool,
    pub gran_no_months: bool,
    pub derived_shared: bool,
    pub _pad11: [u8; 4],
    pub mplan: CSiftPreaggMonthPlan,
    pub stored_granules: bool,
    pub _pad12: [u8; 7],
    pub list_bind: *mut CSiftDerivedListBindCtx,
    pub comp_ix: CTwoCompIndex,
    pub shared_comp: *mut c_void,
    pub null_sub_zero_mask: *mut u64,
    pub _pad13: [u8; 8],
    pub sp: CTwoSpineState,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDerivedListBindCtx {
    pub u: *const CTwoUnRun,
    pub ext: *const CSiftTwoExtPlan,
    pub cache_cx: *mut HostMemCtx,
    pub qual_cache: *mut c_void,
    pub mvcc_cache: *mut c_void,
    pub static_quals_ready: bool,
    pub _pad: [u8; 7],
    pub static_quals_canon: *mut c_void,
    pub validations: *mut c_void,
    pub validation_mem: *mut CSiftMemTracker,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTwoQualCacheEntry {
    pub index_oid: u32,
    pub lookup_relid: u32,
    pub where_str: *mut c_char,
    pub matched: bool,
    pub _pad: [u8; 7],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTwoLookupValidation {
    pub index: u32,
    pub _pad: u32,
    pub snapshot: *mut c_void,
    pub cache: *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTwoSharedArm {
    pub outer_spec: *const CSiftAggSpec,
    pub outer_group: *mut c_void,
    pub plan: *const CSiftTwoCellsPlan,
    pub inner_spec: *const CSiftAggSpec,
    pub inner_group: *mut c_void,
    pub stats: *mut CSiftAggScanStats,
    pub star: *mut c_void,
    pub cov: *mut CSiftTwoCoverage,
    pub allow_bail: bool,
    pub allow_partial: bool,
    pub bailed: bool,
    pub used_fallback: bool,
    pub has_l0_overlay: bool,
    pub needs_stream: bool,
    pub handled: bool,
    pub _pad: u8,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTwoCoverage {
    pub cx: *mut HostMemCtx,
    pub date_leaf: c_int,
    pub any_covered: bool,
    pub any_uncovered: bool,
    pub _pad0: [u8; 2],
    pub all_arms_mask: u32,
    pub partial_arms: bool,
    pub _pad1: [u8; 3],
    pub entries: *mut CSiftTwoGranCov,
    pub nentries: c_int,
    pub cap: c_int,
    pub ht: *mut u32,
    pub hmask: u32,
    pub _pad2: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTwoKeyPlan {
    pub kind: u8,
    pub _pad0: [u8; 3],
    pub idx: c_int,
    pub dim: c_int,
    pub pay: c_int,
    pub attno: i16,
    pub _pad1: [u8; 2],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTwoBinPred {
    pub ecol: c_int,
    pub nclauses: c_int,
    pub is_or: bool,
    pub want_nonnull: bool,
    pub op: [u8; 4],
    pub _pad: [u8; 2],
    pub val: [f64; 4],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTwoAggMap {
    pub src: u32,
    pub ecol: c_int,
    pub inner_key: c_int,
    pub has_bin: bool,
    pub map_only_bin: bool,
    pub _pad: [u8; 2],
    pub bin: CSiftTwoBinPred,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTwoCellsPlan {
    pub inner_elem_dims: u64,
    pub outer_dims: u64,
    pub key_ecol: [c_int; TWO_MAX_KEYS],
    pub month_key_idx: c_int,
    pub _pad: [u8; 4],
    pub rewrite_dist_id: u64,
    pub naggs: c_int,
    pub _pad2: [u8; 4],
    pub agg: [CSiftTwoAggMap; TWO_MAX_AGGS],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTwoDeadLookupPlan {
    pub lookup_relid: u32,
    pub out_attnum: [i16; TWO_STAR_MAX_PAY],
    pub key_attnum: [i16; TWO_STAR_MAX_KEYS],
    pub out_slot: [i16; TWO_STAR_MAX_PAY],
    pub key_slot: [i16; TWO_STAR_MAX_KEYS],
    pub _pad0: [u8; 4],
    pub static_quals: *mut c_void,
    pub unique_keys: *mut c_void,
    pub has_limit_one: bool,
    pub parameterized: bool,
    pub _pad1: [u8; 6],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTwoDeadLookup {
    pub key: [CSiftAggCol; TWO_STAR_MAX_KEYS],
    pub key_mask: u32,
    pub raw_elem_cols: u64,
    pub resid_dead_pay: [i8; TWO_XELEM_COLS],
    pub jexpr_dead_pay: *mut i8,
    pub dim_states: *const c_void,
    pub plan: CSiftTwoDeadLookupPlan,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTwoExtPlan {
    pub base: CSiftTwoCellsPlan,
    pub magic: u32,
    pub keys: [CSiftTwoKeyPlan; TWO_MAX_KEYS],
    pub n_spine_keys: c_int,
    pub spine_keys: [CSiftTwoKeyPlan; TWO_STAR_MAX_KEYS],
    pub has_month: bool,
    pub month_shifted: bool,
    pub _pad0: [u8; 2],
    pub month_unit: u32,
    pub month_date_col: CSiftAggCol,
    pub month_date_rcol: c_int,
    pub month_iv_pay: c_int,
    pub _pad1: [u8; 4],
    pub month_const_iv: CInterval,
    pub mapped_elem_quals: *mut c_void,
    pub mapped_elem_where_cols: u64,
    pub mapped_elem_multi_in_cols: u64,
    pub elem_where_cols: u64,
    pub elem_where_multi_cols: u64,
    pub elem_notnull_cols: u64,
    pub filter_ecol: c_int,
    pub agg_fclause: [c_int; TWO_MAX_AGGS],
    pub mapping_entity_dim: c_int,
    pub lookup_dims: u32,
    pub lookup_group_pay: [u32; TWO_STAR_MAX_DIMS],
    pub lookup_common_pay: [u32; TWO_STAR_MAX_DIMS],
    pub bail_no_cube: bool,
    pub _pad2: [u8; 3],
    pub data_bailed: *mut bool,
    pub jexpr_keys: *mut c_void,
    pub derive_mask: u32,
    pub _pad3: [u8; 4],
    pub spine_hash: *mut c_void,
    pub arm_desc: *mut c_void,
    pub outer_inputs: *const c_void,
    pub spine_cell_keys: *const c_void,
    pub nconsts: c_int,
    pub _pad4: [u8; 4],
    pub consts: [*const c_void; TWO_MAX_KEYS + TWO_STAR_MAX_KEYS],
    pub dead_left_dim: c_int,
    pub _pad5: [u8; 4],
    pub dead_lookup: CSiftTwoDeadLookup,
    pub mapped_raw_leaf: c_int,
    pub _pad6: [u8; 4],
    pub mapped_notnull_elem_mask: u64,
    pub mapped_null_elem_mask: u64,
    pub njexpr: c_int,
    pub _pad7: [u8; 4],
    pub jexpr_elem_slot: *mut i8,
    pub pair_disjoint_ecol: c_int,
    pub pair_rollup_ok: bool,
    pub _pad8: [u8; 3],
    pub pair_ok_grans: *mut c_void,
    pub pair_check_grans: *mut c_void,
    pub jexpr_cache: *mut *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftPreaggStored {
    pub index: *mut c_void,
    pub heap: *mut c_void,
    pub ledger: SiftDerivedLedger,
    pub cursor: *mut c_void,
    pub att_bloom: u64,
    pub inputs: *const c_void,
    pub live: bool,
    pub _pad0: [u8; 7],
    pub binding: [u8; 32],
    pub granularity: u32,
    pub has_lookup: bool,
    pub ndims: u8,
    pub _pad1: [u8; 2],
    pub cell_size: u32,
    pub _pad2: [u8; 4],
    pub derived_bytes: u64,
    pub nblocks: u32,
    pub _pad3: [u8; 4],
    pub plan_layout: CSiftPreaggBindLayout,
    pub guarded: bool,
    pub scanned: bool,
    pub rejected: bool,
    pub ledger_loaded: bool,
    pub ledger_ready: bool,
    pub open_noted: bool,
    pub attached: bool,
    pub _pad4: u8,
    pub _tail: [u8; 56],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftPreaggCubeStats {
    pub bytes: u64,
    pub est_cells: f64,
    pub cell_size: u32,
    pub ndims: u8,
    pub _pad: [u8; 3],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggPgIn {
    pub typid: u32,
    pub scale: i32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftAggPgItem {
    pub expr: *const c_void,
    pub _pad0: [u8; 4],
    pub nin: c_int,
    pub col: [CSiftAggCol; TWO_MAX_COLS],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTwoPsStep {
    pub kind: c_int,
    pub nplans: c_int,
    pub nparams: c_int,
    pub _pad0: c_int,
    pub plans: *mut *mut c_void,
    pub child: *mut c_void,
    pub next_k: i16,
    pub next_p: i16,
    pub paramnos: [c_int; 16],
    pub _pad1: [u8; 4],
    pub pk_val: i64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggBound {
    pub slot: c_int,
    pub has_lo: bool,
    pub has_hi: bool,
    pub _pad0: [u8; 2],
    pub lo: i64,
    pub hi: i64,
    pub isnull: bool,
    pub _pad1: [u8; 7],
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct CTwoUnCol {
    pub leaf: c_int,
    pub _pad0: [u8; 4],
    pub month: bool,
    pub json: bool,
    pub jtype: bool,
    pub _pad1: [u8; 25],
    pub member: bool,
    pub _pad2: [u8; 35],
    pub mask: c_int,
    pub _pad3: [u8; 28],
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct CTwoUnStream {
    pub _pad0: [u8; 140],
    pub etype: [u32; TWO_XELEM_COLS],
    pub _pad1: [u8; 28],
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct CTwoAggPipe {
    pub _pad0: [u8; 56],
    pub dim: [*const CSiftStarDim; TWO_STAR_MAX_DIMS],
    pub found: [*mut c_void; TWO_STAR_MAX_DIMS],
    pub _pad1: [u8; 64],
    pub nparts: [c_int; TWO_STAR_MAX_DIMS],
    pub _pad2: [u8; 68],
    pub fslot: [[c_int; TWO_STAR_MAX_KEYS]; TWO_STAR_MAX_DIMS],
    pub _pad3: [u8; 1188],
    pub rslot: [c_int; TWO_STAR_MAX_DIMS],
    pub _pad4: [u8; 64],
    pub key_slot: *const c_int,
    pub _pad5: [u8; 376],
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct CTwoPullSpec {
    pub _pad0: [u8; 48],
    pub npred: c_int,
    pub _pad1: [u8; 4],
    pub pred: *const SiftColPred,
    pub _pad2: [u8; 32],
    pub gran_sink: Option<unsafe extern "C" fn(*mut c_void, *const CSiftF2GranOffer) -> bool>,
    pub gran_flush: Option<unsafe extern "C" fn(*mut c_void)>,
    pub gran_arg: *mut c_void,
    pub gran_bail: *mut bool,
    pub router: *const c_void,
    pub skip_gens: *const u64,
    pub nskip_gens: c_int,
    pub _pad3: [u8; 4],
    pub plan: *const c_void,
    pub skip_slabs: bool,
    pub _pad4: [u8; 7],
}

#[repr(C, align(64))]
#[derive(Copy, Clone)]
pub struct CTwoUnRun {
    pub _pad0: [u8; 8],
    pub spec: *const CSiftAggSpec,
    pub x: *const CSiftAggExt,
    pub host: *mut c_void,
    pub _pad1: [u8; 8],
    pub stats: *mut CSiftAggScanStats,
    pub vet_heap: *mut c_void,
    pub _vet_rest: [u8; 72],
    pub vis: [u8; 152],
    pub _pad2: [u8; 16],
    pub star: *mut c_void,
    pub _pad3: [u8; 80],
    pub pipe: *mut CTwoAggPipe,
    pub _pad4: [u8; 8888],
    pub ncols: c_int,
    pub _pad5: [u8; 4],
    pub cols: *mut CTwoUnCol,
    pub _pad6: [u8; 4],
    pub nel: c_int,
    pub _pad7: [u8; 24],
    pub st: [CTwoUnStream; 4],
    pub _pad8: [u8; 2114],
    pub where_preds: bool,
    pub _pad9: [u8; 2157],
    pub eev: *mut c_void,
    pub _pad10: [u8; 28648],
    pub em_pgslot: *const *const c_int,
    pub _pad11: [u8; 112],
    pub pull: *mut c_void,
    pub _pad12: [u8; 8],
    pub ps: CTwoPullSpec,
    pub _pad13: [u8; 5792],
}

#[repr(C, align(64))]
#[derive(Copy, Clone)]
pub struct CTwoBatchSel {
    pub mask: [u64; TWO_VEC_WORDS],
    pub _rest: [u8; 4160],
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftPreaggPlanPrefix {
    pub _pad0: [u8; 4],
    pub ncubes: c_int,
    pub _pad1: [u8; 24],
    pub cube: [CSiftPreaggCubeDesc; TWO_MAX_CUBES],
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftPreaggIndexSpecPrefix {
    pub granularity: u32,
    pub _pad: u32,
    pub plan: CSiftPreaggPlanPrefix,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftPartDict {
    pub col: u16,
    pub kind: u8,
    pub _pad0: u8,
    pub n: u32,
    pub off: *const u32,
    pub bytes: *const u8,
    pub fsst: *mut c_void,
    pub zstd_ddict: *const c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggElemEnum {
    pub hash: [u64; 4],
    pub cnt: [u32; 4],
}

#[repr(C, align(8))]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggFamilyCubeMeta {
    pub _pad0: [u8; 6],
    pub cal_transforms: u16,
    pub _pad1: [u64; 8],
}

#[repr(C, align(8))]
#[derive(Copy, Clone)]
pub struct CSiftPreaggFamilyMeta {
    pub _pad0: [u8; 6],
    pub ncubes: u16,
    pub _pad1: [u64; 3],
    pub cube: [CSiftPreaggFamilyCubeMeta; TWO_MAX_CUBES],
}

const _: () = {
    assert!(size_of::<CTwoReqAttr>() == 12);
    assert!(size_of::<CTwoJExpr>() == 3096);
    assert!(size_of::<CTwoLookupKey>() == 24);
    assert!(size_of::<CTwoPartBind>() == 6424);
    assert!(offset_of!(CTwoPartBind, pbind) == 4744);
    assert!(offset_of!(CTwoPartBind, eb) == 4832);
    assert!(offset_of!(CTwoPartBind, dict) == 5272);
    assert!(offset_of!(CTwoPartBind, ddict) == 6040);
    assert!(size_of::<CTwoCompIndex>() == 32);
    assert!(size_of::<CTwoKeyValue>() == 16 && align_of::<CTwoKeyValue>() == 16);
    assert!(size_of::<CTwoSpineProbeEntry>() == 160);
    assert!(size_of::<CTwoSpineState>() == 102464);
    assert!(offset_of!(CTwoSpineState, jexpr) == 2408);
    assert!(offset_of!(CTwoSpineState, probe_cache_cx) == 102424);
    assert!(size_of::<CTwoPullProgress>() == 16);
    assert!(size_of::<CTwoPreaggCtx>() == 123360 && align_of::<CTwoPreaggCtx>() == 16);
    assert!(offset_of!(CTwoPreaggCtx, pb) == 14312);
    assert!(offset_of!(CTwoPreaggCtx, sp) == 20896);
    assert!(size_of::<CSiftDerivedListBindCtx>() == 72);
    assert!(size_of::<CSiftTwoSharedArm>() == 72);
    assert!(size_of::<CSiftTwoCoverage>() == 56);
    assert!(size_of::<CSiftTwoKeyPlan>() == 20);
    assert!(size_of::<CSiftTwoBinPred>() == 48);
    assert!(size_of::<CSiftTwoAggMap>() == 64);
    assert!(size_of::<CSiftTwoCellsPlan>() == 4264);
    assert!(size_of::<CSiftTwoDeadLookupPlan>() == 128);
    assert!(size_of::<CSiftTwoDeadLookup>() == 528);
    assert!(size_of::<CSiftTwoExtPlan>() == 6592);
    assert!(size_of::<CSiftPreaggStored>() == 7776);
    assert!(offset_of!(CSiftPreaggStored, plan_layout) == 408);
    assert!(offset_of!(CSiftPreaggStored, rejected) == 7714);
    assert!(size_of::<CTwoUnCol>() == 104);
    assert!(size_of::<CTwoUnStream>() == 232);
    assert!(size_of::<CTwoAggPipe>() == 2720);
    assert!(size_of::<CTwoPullSpec>() == 168);
    assert!(size_of::<CTwoUnRun>() == 49280 && align_of::<CTwoUnRun>() == 64);
    assert!(offset_of!(CTwoUnRun, cols) == 9288);
    assert!(offset_of!(CTwoUnRun, nel) == 9300);
    assert!(offset_of!(CTwoUnRun, where_preds) == 12370);
    assert!(offset_of!(CTwoUnRun, eev) == 14528);
    assert!(offset_of!(CTwoUnRun, em_pgslot) == 43184);
    assert!(offset_of!(CTwoUnRun, pull) == 43304);
    assert!(offset_of!(CTwoUnRun, ps) == 43320);
    assert!(size_of::<CTwoBatchSel>() == 4416);
    assert!(size_of::<CSiftAggPgItem>() == 11280);
    assert!(size_of::<CSiftAggBound>() == 32);
    assert!(size_of::<CSiftPreaggFamilyMeta>() == 3488);
};

pub use super::abi_ops::*;
