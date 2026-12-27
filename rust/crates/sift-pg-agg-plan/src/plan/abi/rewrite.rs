//! C-ABI struct mirrors and pure planner predicates
//! (`src/agg/plan/{int,join,rewrite}.h`, `src/agg/{engine,ext,unique_key}.h`,
//! `src/agg/expr/pg.h`, `src/agg/cost/ffi.h`, `src/core/store/ops.h`).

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

use crate::plan::abi::star::SIFT_STAR_MAX_PAY;
use sift_pg_agg_abi::agg::{
    CSiftAggExt, CSiftAggSpec, CSiftAggXElem, SIFT_AGG_RESID_COLS, SIFT_AGG_XSTREAMS,
    SIFT_STAR_MAX_DIMS,
};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_base::abi::sift_types::SiftColDef;

// Constants from PG & sift headers (none declared in sift-abi)
pub use crate::abi::consts::TIDOID;
pub use crate::plan::consts::PG_CATALOG_NAMESPACE;
pub const ANYOID: u32 = 2276;
pub const BOOLEAN_EQUAL_OP: u32 = 91;
pub const INT4_EQUAL_OP: u32 = 96;
pub const OID_RANGE_ELEM_CONTAINED_OP: u32 = 3891;
pub use crate::plan::consts::F_COUNT_ANY;
pub use sift_agg_vexpr::ast_host::F_COUNT_STAR;
pub const F_SUM_INT2: u32 = 2109;
pub use crate::abi::consts::F_DATE_TIMESTAMP;
pub use crate::plan::consts::F_DATE_PL_INTERVAL;
pub use crate::plan::consts::F_ELEM_CONTAINED_BY_RANGE;
pub use crate::plan::consts::F_EQSEL_OID as F_EQSEL;
pub use crate::plan::consts::F_FLOAT8_FLOAT4_OID as F_FLOAT8_FLOAT4;
pub const F_FLOAT8_NUMERIC: u32 = 1746;
pub use crate::plan::consts::F_INT8_NUMERIC;
pub use crate::plan::consts::F_NUMERIC_INT4_OID as F_NUMERIC_INT4;
pub use crate::plan::consts::F_UNNEST_ANYARRAY;

pub use crate::abi::consts::DT_NOBEGIN;
pub use crate::plan::consts::DATEVAL_NOBEGIN_LONG as DATEVAL_NOBEGIN;
pub use crate::plan::consts::INDEX_VAR;
pub use crate::plan::consts::SELF_ITEM_PTR_ATTNO;
pub const FIRST_LOW_INVALID_HEAP_ATTNO: i32 = -7;
pub const MAX_TUPLE_ATTR_NUMBER: i32 = 1664;

pub use crate::plan::consts::RELKIND_PARTITIONED_TABLE_BYTE as RELKIND_PARTITIONED_TABLE;
pub use crate::plan::consts::RELKIND_RELATION_BYTE as RELKIND_RELATION;
pub use crate::plan::consts::RELOPT_BASEREL_ID as RELOPT_BASEREL;
pub use crate::plan::consts::RELOPT_JOINREL_ID as RELOPT_JOINREL;
pub use crate::plan::consts::RELOPT_OTHER_MEMBER_REL_ID as RELOPT_OTHER_MEMBER_REL;
pub const RELOPT_UPPER_REL: u32 = 4;
pub const AGG_PLAIN: u32 = 0;
pub const AGG_SORTED: u32 = 1;
pub const AGG_HASHED: u32 = 2;

pub use crate::abi::consts::{
    PVC_INCLUDE_AGGREGATES, PVC_INCLUDE_WINDOWFUNCS, PVC_RECURSE_PLACEHOLDERS,
};
pub const PVC_INCLUDE_PLACEHOLDERS: i32 = 0x0010;
pub use crate::plan::consts::QTW_EXAMINE_RTES_BEFORE;
pub use crate::plan::consts::QTW_IGNORE_CTE_SUBQUERIES_INT as QTW_IGNORE_CTE_SUBQUERIES;
pub use crate::plan::consts::QTW_IGNORE_JOINALIASES_INT as QTW_IGNORE_JOINALIASES;
pub use crate::plan::consts::QTW_IGNORE_RANGE_TABLE_INT as QTW_IGNORE_RANGE_TABLE;
pub use crate::plan::consts::QTW_IGNORE_RT_SUBQUERIES_INT as QTW_IGNORE_RT_SUBQUERIES;
pub const QTW_DONT_COPY_QUERY: i32 = 0x40;
pub const TYPECACHE_EQ_OPR: i32 = 0x0001;
pub const TYPECACHE_LT_OPR: i32 = 0x0002;
pub const TYPECACHE_GT_OPR: i32 = 0x0004;
pub const TYPECACHE_HASH_PROC: i32 = 0x0010;
pub const TYPECACHE_BTREE_OPFAMILY: i32 = 0x0200;
pub const TYPECACHE_RANGE_INFO: i32 = 0x0800;

pub use crate::abi::consts::SIFT_AGG_BQ_RELID;
pub use crate::abi::consts::SIFT_AGG_JHELD_VATT;
pub use crate::abi::consts::SIFT_AGG_JINT_VATT;
pub use crate::abi::consts::SIFT_AGG_JPRES_VATT;
pub use crate::abi::consts::SIFT_AGG_JVIRT_SPAN;
pub use crate::abi::consts::SIFT_AGG_JVIRT_VATT;
pub use crate::abi::consts::SIFT_AGG_SCALE_DATUM;
pub use crate::abi::consts::SIFT_AGG_SCORE_ATTNO;
pub use crate::plan::consts::SIFT_AGG_ELEM_PRESENT_ATTNO as SIFT_AGG_ELEM_PRESENT;
pub use crate::plan::consts::SIFT_AGG_PARAM_ROWS_ID as SIFT_AGG_PARAM_ROWS;
pub use sift_pg_agg_exec::abi::par::SIFT_AGG_ROWS_ALL;
pub use sift_pg_agg_exec::abi::par::SIFT_ROWS_MORSELS;
pub const SIFT_FUSE_PATHS_DONE: u8 = 0x01;
pub use crate::plan::consts::SIFT_OPEN_OPS;
pub const SIFT_OPEN_PART_OPS: f64 = 7000.0;
pub const SIFT_BQ_SCAN: i32 = 0;
pub const SIFT_BQ_HEAP: i32 = 6;
pub const SIFT_LIKE_INFIX_MIN: i32 = 3;
pub const COL_STRAT_LIKE: i32 = 7;
pub const COL_STRAT_NOT_LIKE: i32 = 9;
pub use crate::abi::consts::SAGG_J_INNER_EQUI;
pub use crate::abi::consts::SAGG_J_LEFT_EQUI;
pub use crate::abi::consts::SAGG_SRC_ATTR;
pub use crate::abi::consts::SAGG_SRC_DIM;
pub use crate::abi::consts::SAGG_SRC_ELEM;
pub use crate::abi::consts::SVD_PG_EXPR;
pub use crate::plan::consts::AGG_OP_NE;
pub use crate::plan::consts::SAGG_E_EACH;
pub use crate::plan::consts::SAGG_E_EACH_TEXT;
pub use crate::plan::consts::SAGG_J_FULL_EQUI;
pub use crate::plan::consts::SAGG_J_RIGHT_EQUI;
pub use crate::plan::consts::SAGG_OUT_KEY;
pub use crate::plan::consts::SVD_NUM_EXPR;
pub use sift_pg_agg_exec::abi::par::SAGG_OUT_DIM_HEAP;
pub use sift_pg_agg_exec::abi::par::SAGG_OUT_HEAP;
pub use sift_pg_agg_exec::abi::par::SAGG_OUT_TOTAL;

pub use crate::abi::consts::AGG_REFUSE_NONE;
pub use crate::plan::consts::AGG_REFUSE_KEY;
pub use crate::plan::consts::AGG_REFUSE_NO_SOURCE;
pub use crate::plan::consts::AGG_REFUSE_OTHER;
pub use crate::plan::consts::AGG_REFUSE_WHERE;
pub use sift_pg_base::abi::consts::AGG_REFUSE_AGGREGATE;
pub const AGG_REFUSE_JSONB: u32 = 6;
pub const AGG_REFUSE_JSON_ORDER: u32 = 7;
pub const AGG_REFUSE_FORMAT: u32 = 8;
pub const AGG_REFUSE_TOPN_SHAPE: u32 = 10;
pub use crate::abi::consts::AGG_REFUSE_COST;

pub use crate::plan::consts::SIFT_AGG_ARM_SINGLE;
pub const SIFT_AGG_ARM_TOPN: &[u8] = b"topn\0";
pub const SIFT_AGG_ARM_SEARCH: &[u8] = b"search\0";

// Node tag codes returned by `sift_pl_node_get(0, ...)`
pub const REWRITE_TAG_QUERY: u64 = 1;
pub const REWRITE_TAG_RTE: u64 = 2;
pub const REWRITE_TAG_RTR: u64 = 3;
pub const REWRITE_TAG_FROM_EXPR: u64 = 4;
pub const REWRITE_TAG_JOIN_EXPR: u64 = 5;
pub const TAG_SETOP: u64 = 6;
pub const TAG_CTE: u64 = 7;
pub const TAG_TARGET_ENTRY: u64 = 8;
pub const TAG_SORT_GROUP: u64 = 9;
pub const REWRITE_TAG_VAR: u64 = 10;
pub const REWRITE_TAG_CONST: u64 = 11;
pub const REWRITE_TAG_PARAM: u64 = 12;
pub const REWRITE_TAG_RELABEL: u64 = 13;
pub const TAG_OP_EXPR: u64 = 14;
pub const TAG_FUNC_EXPR: u64 = 15;
pub const TAG_BOOL_EXPR: u64 = 16;
pub const REWRITE_TAG_BOOL_TEST: u64 = 17;
pub const TAG_NULL_TEST: u64 = 18;
pub const REWRITE_TAG_CASE_EXPR: u64 = 19;
pub const TAG_CASE_WHEN: u64 = 20;
pub const REWRITE_TAG_COALESCE: u64 = 21;
pub const REWRITE_TAG_NULLIF: u64 = 22;
pub const REWRITE_TAG_DISTINCT_EXPR: u64 = 23;
pub const REWRITE_TAG_ROW_CMP: u64 = 24;
pub const REWRITE_TAG_SAOP: u64 = 25;
pub const REWRITE_TAG_SUBLINK: u64 = 26;
pub const REWRITE_TAG_SUBPLAN: u64 = 27;
pub const REWRITE_TAG_AGGREF: u64 = 28;
pub const REWRITE_TAG_WINDOW_FUNC: u64 = 29;
pub const REWRITE_TAG_PHV: u64 = 31;
pub const REWRITE_TAG_LIST: u64 = 32;
pub const REWRITE_TAG_ARRAY_EXPR: u64 = 33;
pub const TAG_COLLATE_EXPR: u64 = 34;
pub const TAG_GROUPING_FUNC: u64 = 35;
pub const REWRITE_TAG_JSON_EXPR: u64 = 36;
pub const REWRITE_TAG_CUSTOM_SCAN: u64 = 37;
pub const REWRITE_TAG_APPEND: u64 = 38;
pub const REWRITE_TAG_MERGE_APPEND: u64 = 39;
pub const REWRITE_TAG_SUBQUERY_SCAN: u64 = 40;
pub const REWRITE_TAG_NESTLOOP: u64 = 41;
pub const REWRITE_TAG_CUSTOM_PATH: u64 = 51;
pub const REWRITE_TAG_PROJ_PATH: u64 = 52;
pub const TAG_WINDOW_PATH: u64 = 53;
pub const TAG_SUBQ_PATH: u64 = 54;
pub const REWRITE_TAG_SORT_PATH: u64 = 55;
pub const REWRITE_TAG_INCSORT_PATH: u64 = 56;
pub const REWRITE_TAG_GATHER_MERGE_PATH: u64 = 58;
pub const REWRITE_TAG_AGG_PATH: u64 = 59;
pub const TAG_GROUP_PATH: u64 = 60;
pub const TAG_GSETS_PATH: u64 = 61;
pub const REWRITE_TAG_ROW_EXPR: u64 = 72;
pub const TAG_MINMAX_EXPR: u64 = 73;
pub const TAG_COERCE_IO: u64 = 74;
pub const REWRITE_TAG_ALT_SUBPLAN: u64 = 75;

pub use sift_pg_agg_exec::unnest::leaf::CSiftAggLeaves;

pub use sift_pg_agg_exec::abi::win_topn::CSiftStoreSchema;

/// C-ABI mirror of `AggPlan` (`src/agg/plan/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAggPlan {
    pub root: *mut sift_abi::HostPlannerInfo,
    pub rel: *mut c_void,
    pub pg_input: *mut c_void,
    pub out: *mut c_void,
    pub numeric_fallback: *mut c_void,
    pub relid: u32,
    pub index: *mut sift_abi::HostRel,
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
    pub scan_tlist: *mut sift_abi::PgList,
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

pub use sift_pg_agg_exec::abi::agg::CSiftAggFunc;

pub use sift_pg_agg_abi::f2_agg_preagg_core::CSiftAggPgItem;

/// C-ABI mirror of `SiftAggCostIn` (`src/agg/cost/ffi.h`).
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

/// C-ABI mirror of `SiftAggCompileSnap` (`src/agg/plan/ffi.h`).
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

/// C-ABI mirror of `SiftAggResolver` (`src/agg/plan/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggResolver {
    pub column: *const c_void,
    pub ctx: *mut c_void,
    pub arith_ok: bool,
    pub elem_relid: u32,
}

pub use crate::abi::sift_types::CSiftAggKey;

pub use crate::plan::abi::scope::CSiftScopeLayoutDim;

pub use crate::plan::abi::scope::CSiftScopeLayoutRollup;

pub use crate::plan::abi::scope::CSiftScopeLayoutListCube;

pub use crate::plan::abi::scope::CSiftScopeLayout;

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
    x.ndims > 0 || x.series.lo > 0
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
