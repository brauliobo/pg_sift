//! C-ABI struct mirrors and pure planner predicates
//! (`src/agg/plan/{int,join,rewrite}.h`, `src/agg/{engine,ext,unique_key}.h`,
//! `src/agg/expr/pg.h`, `src/agg/cost/cost.h`, `src/core/store/ops.h`).

#![cfg(feature = "host-pg")]

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::MaybeUninit;

use sift_abi::agg::{
    SAGG_AVG_DISTINCT, SAGG_C_BOOL, SAGG_C_DATUM, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_NONE,
    SAGG_C_TEXT, SAGG_COUNT_DISTINCT, SAGG_COUNT_ROWS, SAGG_COUNT_STAR, SAGG_GROUPING,
    SAGG_SUM_DISTINCT,
};
use sift_abi::pg::{
    BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, JSONBOID, NUMERICOID,
    TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID, VARCHAROID,
};

use crate::agg::plan::abi::star::SIFT_STAR_MAX_PAY;
use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::am_table_ffi::col_api::{SiftColDef, SiftColSchema};
use crate::r3_aex_ffi::agg_abi::{
    CSiftAggExt, CSiftAggSpec, CSiftAggXElem, SIFT_AGG_MAX_KEYS, SIFT_AGG_RESID_COLS,
    SIFT_AGG_XSTREAMS, SIFT_STAR_MAX_DIMS,
};

// Constants from PG & sift headers (none declared in sift-abi)
pub(crate) use crate::abi::consts::TIDOID;
pub(crate) use crate::agg::plan::consts::PG_CATALOG_NAMESPACE;
pub const ANYOID: u32 = 2276;
pub const BOOLEAN_EQUAL_OP: u32 = 91;
pub const INT4_EQUAL_OP: u32 = 96;
pub const OID_RANGE_ELEM_CONTAINED_OP: u32 = 3891;
pub(crate) use crate::agg::plan::consts::F_COUNT_ANY;
pub const F_COUNT_STAR: u32 = 2803;
pub const F_SUM_INT2: u32 = 2109;
pub(crate) use crate::abi::consts::F_DATE_TIMESTAMP;
pub(crate) use crate::agg::plan::consts::F_DATE_PL_INTERVAL;
pub(crate) use crate::agg::plan::consts::F_ELEM_CONTAINED_BY_RANGE;
pub const F_EQSEL: u32 = 101;
pub const F_FLOAT8_FLOAT4: u32 = 311;
pub const F_FLOAT8_NUMERIC: u32 = 1746;
pub const F_INT8_NUMERIC: u32 = 1779;
pub const F_NUMERIC_INT4: u32 = 1740;
pub(crate) use crate::agg::plan::consts::F_UNNEST_ANYARRAY;

pub const DATEVAL_NOBEGIN: i64 = i32::MIN as i64;
pub(crate) use crate::abi::consts::DT_NOBEGIN;
pub(crate) use crate::agg::plan::consts::INDEX_VAR;
pub const SELF_ITEM_PTR_ATTNO: i16 = -1;
pub const FIRST_LOW_INVALID_HEAP_ATTNO: i32 = -7;
pub const MAX_TUPLE_ATTR_NUMBER: i32 = 1664;

pub const RELKIND_RELATION: u8 = b'r';
pub const RELKIND_PARTITIONED_TABLE: u8 = b'p';
pub const RELOPT_BASEREL: u32 = 0;
pub const RELOPT_JOINREL: u32 = 1;
pub const RELOPT_OTHER_MEMBER_REL: u32 = 2;
pub const RELOPT_UPPER_REL: u32 = 4;
pub const AGG_PLAIN: u32 = 0;
pub const AGG_SORTED: u32 = 1;
pub const AGG_HASHED: u32 = 2;

pub(crate) use crate::agg::plan::consts::PVC_INCLUDE_AGGREGATES;
pub const PVC_INCLUDE_WINDOWFUNCS: i32 = 0x0004;
pub const PVC_INCLUDE_PLACEHOLDERS: i32 = 0x0010;
pub const PVC_RECURSE_PLACEHOLDERS: i32 = 0x0020;
pub const QTW_IGNORE_RT_SUBQUERIES: i32 = 0x01;
pub const QTW_IGNORE_CTE_SUBQUERIES: i32 = 0x02;
pub const QTW_IGNORE_JOINALIASES: i32 = 0x04;
pub const QTW_IGNORE_RANGE_TABLE: i32 = 0x08;
pub(crate) use crate::agg::plan::consts::QTW_EXAMINE_RTES_BEFORE;
pub const QTW_DONT_COPY_QUERY: i32 = 0x40;
pub const TYPECACHE_EQ_OPR: i32 = 0x0001;
pub const TYPECACHE_LT_OPR: i32 = 0x0002;
pub const TYPECACHE_GT_OPR: i32 = 0x0004;
pub const TYPECACHE_HASH_PROC: i32 = 0x0010;
pub const TYPECACHE_BTREE_OPFAMILY: i32 = 0x0200;
pub const TYPECACHE_RANGE_INFO: i32 = 0x0800;

pub(crate) use crate::abi::consts::SIFT_AGG_JHELD_VATT;
pub(crate) use crate::abi::consts::SIFT_AGG_JINT_VATT;
pub(crate) use crate::abi::consts::SIFT_AGG_JPRES_VATT;
pub(crate) use crate::abi::consts::SIFT_AGG_JVIRT_SPAN;
pub(crate) use crate::abi::consts::SIFT_AGG_JVIRT_VATT;
pub(crate) use crate::abi::consts::SIFT_AGG_SCALE_DATUM;
pub(crate) use crate::abi::consts::SIFT_AGG_SCORE_ATTNO;
pub const SIFT_AGG_ELEM_PRESENT: i16 = (1 << 13) - 1;
pub(crate) use crate::abi::consts::SIFT_AGG_BQ_RELID;
pub const SIFT_AGG_ROWS_ALL: u32 = u32::MAX;
pub const SIFT_AGG_PARAM_ROWS: u32 = 100;
pub const SIFT_ROWS_MORSELS: u8 = 0x10;
pub const SIFT_FUSE_PATHS_DONE: u8 = 0x01;
pub(crate) use crate::agg::plan::consts::SIFT_OPEN_OPS;
pub const SIFT_OPEN_PART_OPS: f64 = 7000.0;
pub const SIFT_BQ_SCAN: i32 = 0;
pub const SIFT_BQ_HEAP: i32 = 6;
pub const SIFT_LIKE_INFIX_MIN: i32 = 3;
pub const COL_STRAT_LIKE: i32 = 7;
pub const COL_STRAT_NOT_LIKE: i32 = 9;
pub(crate) use crate::abi::consts::SAGG_SRC_ATTR;
pub(crate) use crate::abi::consts::SAGG_SRC_DIM;
pub(crate) use crate::abi::consts::SAGG_SRC_ELEM;
pub const SAGG_OUT_HEAP: u32 = 0;
pub(crate) use crate::agg::plan::consts::SAGG_OUT_KEY;
pub const SAGG_OUT_TOTAL: u32 = 2;
pub const SAGG_OUT_DIM_HEAP: u32 = 3;
pub(crate) use crate::abi::consts::SAGG_J_INNER_EQUI;
pub(crate) use crate::abi::consts::SAGG_J_LEFT_EQUI;
pub(crate) use crate::abi::consts::SVD_PG_EXPR;
pub(crate) use crate::agg::plan::consts::SAGG_E_EACH;
pub(crate) use crate::agg::plan::consts::SAGG_E_EACH_TEXT;
pub(crate) use crate::agg::plan::consts::SAGG_J_FULL_EQUI;
pub(crate) use crate::agg::plan::consts::SAGG_J_RIGHT_EQUI;
pub(crate) use crate::agg::plan::consts::SVD_NUM_EXPR;
pub const AGG_OP_NE: i32 = 6;

pub(crate) use crate::abi::consts::AGG_REFUSE_NONE;
pub(crate) use crate::agg::plan::consts::AGG_REFUSE_NO_SOURCE;
pub(crate) use crate::agg::plan::consts::AGG_REFUSE_OTHER;
pub(crate) use crate::agg::plan::consts::AGG_REFUSE_WHERE;
pub const AGG_REFUSE_AGGREGATE: u32 = 4;
pub(crate) use crate::agg::plan::consts::AGG_REFUSE_KEY;
pub const AGG_REFUSE_JSONB: u32 = 6;
pub const AGG_REFUSE_JSON_ORDER: u32 = 7;
pub const AGG_REFUSE_FORMAT: u32 = 8;
pub const AGG_REFUSE_TOPN_SHAPE: u32 = 10;
pub(crate) use crate::abi::consts::AGG_REFUSE_COST;

pub const SIFT_AGG_ARM_SINGLE: &[u8] = b"single\0";
pub const SIFT_AGG_ARM_TOPN: &[u8] = b"topn\0";
pub const SIFT_AGG_ARM_SEARCH: &[u8] = b"search\0";

// Node tag codes returned by `sift_pl_node_get(0, ...)`
pub const TAG_QUERY: u64 = 1;
pub const TAG_RTE: u64 = 2;
pub const TAG_RTR: u64 = 3;
pub const TAG_FROM_EXPR: u64 = 4;
pub const TAG_JOIN_EXPR: u64 = 5;
pub const TAG_SETOP: u64 = 6;
pub const TAG_CTE: u64 = 7;
pub const TAG_TARGET_ENTRY: u64 = 8;
pub const TAG_SORT_GROUP: u64 = 9;
pub const TAG_VAR: u64 = 10;
pub const TAG_CONST: u64 = 11;
pub const TAG_PARAM: u64 = 12;
pub const TAG_RELABEL: u64 = 13;
pub const TAG_OP_EXPR: u64 = 14;
pub const TAG_FUNC_EXPR: u64 = 15;
pub const TAG_BOOL_EXPR: u64 = 16;
pub const TAG_BOOL_TEST: u64 = 17;
pub const TAG_NULL_TEST: u64 = 18;
pub const TAG_CASE_EXPR: u64 = 19;
pub const TAG_CASE_WHEN: u64 = 20;
pub const TAG_COALESCE: u64 = 21;
pub const TAG_NULLIF: u64 = 22;
pub const TAG_DISTINCT_EXPR: u64 = 23;
pub const TAG_ROW_CMP: u64 = 24;
pub const TAG_SAOP: u64 = 25;
pub const TAG_SUBLINK: u64 = 26;
pub const TAG_SUBPLAN: u64 = 27;
pub const TAG_AGGREF: u64 = 28;
pub const TAG_WINDOW_FUNC: u64 = 29;
pub const TAG_PHV: u64 = 31;
pub const TAG_LIST: u64 = 32;
pub const TAG_ARRAY_EXPR: u64 = 33;
pub const TAG_COLLATE_EXPR: u64 = 34;
pub const TAG_GROUPING_FUNC: u64 = 35;
pub const TAG_JSON_EXPR: u64 = 36;
pub const TAG_CUSTOM_SCAN: u64 = 37;
pub const TAG_APPEND: u64 = 38;
pub const TAG_MERGE_APPEND: u64 = 39;
pub const TAG_SUBQUERY_SCAN: u64 = 40;
pub const TAG_NESTLOOP: u64 = 41;
pub const TAG_CUSTOM_PATH: u64 = 51;
pub const TAG_PROJ_PATH: u64 = 52;
pub const TAG_WINDOW_PATH: u64 = 53;
pub const TAG_SUBQ_PATH: u64 = 54;
pub const TAG_SORT_PATH: u64 = 55;
pub const TAG_INCSORT_PATH: u64 = 56;
pub const TAG_GATHER_MERGE_PATH: u64 = 58;
pub const TAG_AGG_PATH: u64 = 59;
pub const TAG_GROUP_PATH: u64 = 60;
pub const TAG_GSETS_PATH: u64 = 61;
pub const TAG_ROW_EXPR: u64 = 72;
pub const TAG_MINMAX_EXPR: u64 = 73;
pub const TAG_COERCE_IO: u64 = 74;
pub const TAG_ALT_SUBPLAN: u64 = 75;

/// C-ABI mirror of `SiftAggLeaves` (`src/agg/plan/int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggLeaves {
    pub schema: *const SiftColSchema,
    pub first: *const c_int,
    pub nleaves: *const c_int,
    pub json: *const bool,
}

/// C-ABI mirror of `SiftStoreSchema` (`src/core/store/ops.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStoreSchema {
    pub natts: c_int,
    pub is_table: bool,
    pub has_jsonb: bool,
    pub atts: *mut c_void,
    pub leaves: *const SiftColSchema,
    pub att_first: *const c_int,
    pub att_nleaves: *const c_int,
    pub att_opfamily: *const u32,
    pub leaf_kinds: *const u32,
    pub leaf_hints: *const u8,
}

/// C-ABI mirror of `AggPlan` (`src/agg/plan/int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAggPlan {
    pub root: *mut c_void,
    pub rel: *mut c_void,
    pub pg_input: *mut c_void,
    pub out: *mut c_void,
    pub numeric_fallback: *mut c_void,
    pub relid: u32,
    pub index: *mut c_void,
    pub colrel: *const c_void,
    pub leaves: CSiftAggLeaves,
    pub ops: *const c_void,
    pub is_table: bool,
    pub sch: CSiftStoreSchema,
    pub tab_att: *const i16,
    pub part_leaves: *mut c_void,
    pub spec: CSiftAggSpec,
    pub key_bit: *mut c_int,
    pub cap_aggs: c_int,
    pub cap_funcs: c_int,
    pub scan_tlist: *mut c_void,
    pub scan_lookup: *mut c_void,
    pub generated: *mut c_void,
    pub generated_loaded: bool,
    pub freg: *mut c_void,
    pub in_filter: bool,
    pub in_filter_case: bool,
    pub pg_derive: bool,
    pub why: u32,
    pub why_at: *mut c_void,
    pub batch_ok: bool,
    pub xseed: *mut CSiftAggExt,
    pub pair_src: [*mut c_void; SIFT_AGG_RESID_COLS],
    pub dim_rels: *mut c_void,
    pub dim_pexpr: [[*mut c_void; SIFT_STAR_MAX_PAY]; SIFT_STAR_MAX_DIMS],
    pub gen_vars: *mut c_void,
    pub elem_rel: *mut c_void,
    pub elem_ord_attno: c_int,
    pub series_rel: *mut c_void,
    pub pair_doc: i16,
    pub numeric_paths: bool,
    pub check_path_avg: bool,
    pub members: bool,
    pub score_ok: bool,
    pub text: *mut c_void,
    pub text_quals: *mut c_void,
    pub text_queries: *mut c_void,
    pub sub_qual: *const c_void,
    pub key_quals: *mut c_void,
    pub batch_quals: *mut c_void,
    pub tests: *mut c_void,
    pub test_dims: *const c_void,
    pub elem_map: *const c_int,
    pub elem_stream: c_int,
    pub heap_rows: bool,
    pub unmatched_null: bool,
    pub derive_raises: bool,
    pub kexpr_raises: bool,
    pub jexpr_order: c_int,
    pub jexpr_last_order: c_int,
    pub jexpr_unordered: bool,
    pub ext_on_keeps_fact: bool,
    pub ext_no_fanout: bool,
    pub rows_from_store: bool,
    pub cuts: *mut c_void,
    pub lift_rows: f64,
    pub route_why: *const c_char,
    pub no_rewrite: bool,
    pub par_only: bool,
    pub dead_dim_idx: c_int,
    pub dead_dim_startup: f64,
    pub dead_dim_total: f64,
    pub scan: *const c_void,
}

impl CAggPlan {
    /// Returns a zero-initialized `AggPlan`.
    pub fn zeroed() -> Self {
        // SAFETY: `CAggPlan` is an all-zero-valid C POD struct.
        unsafe { MaybeUninit::zeroed().assume_init() }
    }
}

/// C-ABI mirror of `SiftAggRel` (`src/agg/engine.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggRel {
    pub relid: u32,
    pub reloid: u32,
    pub index: *const c_void,
    pub colrel: *const c_void,
    pub table: *const CSiftStoreSchema,
    pub ops: *const c_void,
    pub notnull: *const c_void,
    pub numeric_paths: bool,
    pub int_casts: bool,
}

/// C-ABI mirror of `SiftAggFunc` (`src/agg/engine.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggFunc {
    pub nargs: c_int,
    pub key: [c_int; SIFT_AGG_MAX_KEYS],
}

pub(crate) use crate::f2e_f2agg_ffi::map_kmap_ffi::CSiftAggPgItem;

/// C-ABI mirror of `SiftAggCostIn` (`src/agg/cost/cost.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggCostIn {
    pub open: f64,
    pub qual_row: f64,
    pub tuples: f64,
    pub rows: f64,
    pub pages: f64,
    pub f_prune: f64,
    pub row_frac: f64,
    pub groups: f64,
    pub f_join: f64,
    pub ncols_read: c_int,
    pub natts: c_int,
}

/// C-ABI mirror of `SiftAggCompileSnap` (`src/agg/plan/join.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggCompileSnap {
    pub nderive: c_int,
    pub derive_raises: bool,
    pub nfcols: c_int,
    pub nfilters: c_int,
    pub nfreg: c_int,
    pub npgexpr: c_int,
    pub njmembers: c_int,
    pub njexpr: c_int,
    pub jexpr_row: bool,
    pub nrcol: c_int,
    pub elem: CSiftAggXElem,
    pub elem_nnames: c_int,
    pub nstreams: c_int,
    pub streams: [CSiftAggXElem; SIFT_AGG_XSTREAMS - 1],
    pub stream_nnames: [c_int; SIFT_AGG_XSTREAMS - 1],
    pub npay: [c_int; SIFT_STAR_MAX_DIMS],
    pub jexpr_last_order: c_int,
    pub jexpr_unordered: bool,
    pub heap_rows: bool,
}

/// C-ABI mirror of `SiftAggResolver` (`src/agg/plan/rewrite.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggResolver {
    pub column: *const c_void,
    pub ctx: *mut c_void,
    pub arith_ok: bool,
    pub elem_relid: u32,
}

pub(crate) use crate::abi::sift_types::CSiftAggKey;

/// C-ABI mirror of `SiftScopeLayoutDim` (`src/core/store/ops.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeLayoutDim {
    pub col: c_int,
    pub path: c_int,
    pub kind: u8,
    pub nflags: u8,
    pub flags: [[c_char; 64]; 3],
}

pub(crate) use crate::agg::plan::abi::scope::CSiftScopeLayoutRollup;

/// C-ABI mirror of `SiftScopeLayoutListCube` (`src/core/store/ops.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeLayoutListCube {
    pub parent_leaf: u16,
    pub nstr: u8,
    pub nval: u8,
    pub complete: u8,
    pub str_leaf: [u16; 3],
    pub val_leaf: [u16; 2],
    pub val_is_float: [u8; 2],
}

/// C-ABI mirror of `SiftScopeLayout` (`src/core/store/ops.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeLayout {
    pub summary_gen: u64,
    pub ring_cols: *mut c_void,
    pub topk: c_int,
    pub member_col: c_int,
    pub time_col: c_int,
    pub has_entity_month: bool,
    pub has_em_day_masks: bool,
    pub has_dsets: bool,
    pub nmeas: c_int,
    pub meas_col: [c_int; 128],
    pub meas_path: [c_int; 128],
    pub meas_key: [[c_char; 64]; 128],
    pub float_meas: [u64; 2],
    pub bin_meas: [u64; 2],
    pub complete_map_meas: [u64; 2],
    pub bin_cut: [[f64; 2]; 128],
    pub meas_scale: [u8; 128],
    pub ndims: c_int,
    pub dims: [CSiftScopeLayoutDim; 8],
    pub nrollups: c_int,
    pub rollups: [CSiftScopeLayoutRollup; 4],
    pub nlist_cubes: u8,
    pub list_cubes: [CSiftScopeLayoutListCube; 4],
}

// Pure inline helpers mirroring `src/agg/*.h`

#[inline]
pub fn agg_class(typid: u32) -> u32 {
    match typid {
        INT2OID | INT4OID | DATEOID => SAGG_C_I32,
        INT8OID | TIMESTAMPOID | TIMESTAMPTZOID | NUMERICOID => SAGG_C_I64,
        FLOAT4OID | FLOAT8OID => SAGG_C_F64,
        BOOLOID => SAGG_C_BOOL,
        TEXTOID | VARCHAROID => SAGG_C_TEXT,
        _ => SAGG_C_NONE,
    }
}

#[inline]
pub fn agg_col_class(c: &CSiftAggCol) -> u32 {
    if c.scale == SIFT_AGG_SCALE_DATUM || c.typid == JSONBOID {
        SAGG_C_DATUM
    } else {
        agg_class(c.typid)
    }
}

#[inline]
pub fn agg_kind_distinct(k: u32) -> bool {
    matches!(
        k,
        SAGG_COUNT_DISTINCT | SAGG_SUM_DISTINCT | SAGG_AVG_DISTINCT
    )
}

#[inline]
pub fn agg_kind_reads_column(k: u32) -> bool {
    !matches!(k, SAGG_COUNT_STAR | SAGG_GROUPING | SAGG_COUNT_ROWS)
}

#[inline]
pub fn agg_kind_valued(k: u32) -> bool {
    matches!(k, SAGG_SUM_DISTINCT | SAGG_AVG_DISTINCT)
}

#[inline]
pub fn agg_arg_cmp_type(typid: u32) -> bool {
    matches!(agg_class(typid), SAGG_C_I32 | SAGG_C_I64 | SAGG_C_F64) && typid != NUMERICOID
}

#[inline]
pub fn agg_star_preserves_dim(mode: u32) -> bool {
    matches!(mode, SAGG_J_RIGHT_EQUI | SAGG_J_FULL_EQUI | 10 | 11)
}

#[inline]
pub fn agg_vatt_is_json(att: i32) -> bool {
    att >= SIFT_AGG_JVIRT_VATT
}

#[inline]
pub fn agg_vatt_is_presence(att: i32) -> bool {
    (SIFT_AGG_JPRES_VATT..SIFT_AGG_JPRES_VATT + SIFT_AGG_JVIRT_SPAN).contains(&att)
}

#[inline]
pub fn agg_vatt_raises(att: i32) -> bool {
    const JF8: i32 = SIFT_AGG_JVIRT_VATT + 2 * SIFT_AGG_JVIRT_SPAN;
    (JF8..SIFT_AGG_JPRES_VATT).contains(&att) || att >= SIFT_AGG_JINT_VATT
}

#[inline]
pub unsafe fn col_def_is_present(d: &SiftColDef) -> bool {
    if d.path.is_null() {
        return false;
    }
    // SAFETY: `d.path` is a valid C string.
    let bytes = unsafe { CStr::from_ptr(d.path) }.to_bytes();
    bytes.len() > 8 && bytes.ends_with(b"#present")
}

#[inline]
pub fn agg_spec_rows_fetch(spec: &CSiftAggSpec) -> bool {
    if spec.out.is_null() || spec.nout <= 0 {
        return false;
    }
    for i in 0..spec.nout as usize {
        // SAFETY: `spec.out` has `spec.nout` entries.
        if unsafe { (*spec.out.add(i)).from } == SAGG_OUT_HEAP {
            return true;
        }
    }
    false
}

#[inline]
pub fn agg_ext_piped(ext: *const CSiftAggExt) -> bool {
    if ext.is_null() {
        return false;
    }
    // SAFETY: `ext` is non-null.
    let x = unsafe { &*ext };
    x.ndims > 0 || x.unnest || x.series.r#type != 0
}

#[inline]
pub fn agg_ext_stream(ext: *const CSiftAggExt, stream: i32) -> *const CSiftAggXElem {
    // SAFETY: caller passes valid `ext` and `stream`.
    unsafe {
        if stream <= 0 {
            &raw const (*ext).elem
        } else {
            &raw const (*ext).streams[(stream - 1) as usize]
        }
    }
}

#[inline]
pub fn agg_refused_at(p: &mut CAggPlan, why: u32, at: *mut c_void) -> bool {
    if p.why == AGG_REFUSE_NONE {
        p.why = why;
        p.why_at = at;
    }
    false
}

#[inline]
pub fn zero_col() -> CSiftAggCol {
    // SAFETY: `CSiftAggCol` is POD.
    unsafe { MaybeUninit::zeroed().assume_init() }
}

#[inline]
pub fn zero_spec() -> CSiftAggSpec {
    // SAFETY: `CSiftAggSpec` is POD.
    unsafe { MaybeUninit::zeroed().assume_init() }
}
