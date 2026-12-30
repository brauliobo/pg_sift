#![cfg(feature = "host-pg")]
pub use crate::abi::consts::AGG_REFUSE_COST;
pub use crate::abi::consts::DT_NOBEGIN;
pub use crate::abi::consts::F_DATE_TIMESTAMP;
pub use crate::abi::consts::TIDOID;
pub use crate::abi::consts::{
    AGG_REFUSE_NONE, SAGG_J_INNER_EQUI, SAGG_J_LEFT_EQUI, SAGG_SRC_ATTR, SAGG_SRC_DIM,
    SAGG_SRC_ELEM, SVD_PG_EXPR,
};
pub use crate::abi::consts::{
    PVC_INCLUDE_AGGREGATES, PVC_INCLUDE_WINDOWFUNCS, PVC_RECURSE_PLACEHOLDERS,
};
pub use crate::abi::consts::{
    SIFT_AGG_BQ_RELID, SIFT_AGG_JHELD_VATT, SIFT_AGG_JINT_VATT, SIFT_AGG_JPRES_VATT,
    SIFT_AGG_JVIRT_SPAN, SIFT_AGG_JVIRT_VATT, SIFT_AGG_SCALE_DATUM, SIFT_AGG_SCORE_ATTNO,
};
use crate::plan::abi::star::SIFT_STAR_MAX_PAY;
pub use crate::plan::consts::F_COUNT_ANY;
pub use crate::plan::consts::PG_CATALOG_NAMESPACE;
pub use crate::plan::consts::SIFT_AGG_ARM_SINGLE;
pub use crate::plan::consts::SIFT_OPEN_OPS;
pub use crate::plan::consts::{
    AGG_CMP_NE, AGG_REFUSE_KEY, AGG_REFUSE_NO_SOURCE, AGG_REFUSE_OTHER, AGG_REFUSE_WHERE,
    SAGG_E_EACH, SAGG_E_EACH_TEXT, SAGG_J_FULL_EQUI, SAGG_J_RIGHT_EQUI, SAGG_OUT_KEY, SVD_NUM_EXPR,
};
pub use crate::plan::consts::{
    DATEVAL_NOBEGIN_LONG as DATEVAL_NOBEGIN, F_INT8_NUMERIC, F_NUMERIC_INT4_OID as F_NUMERIC_INT4,
};
pub use crate::plan::consts::{F_DATE_PL_INTERVAL, F_ELEM_CONTAINED_BY_RANGE};
pub use crate::plan::consts::{F_EQSEL_OID as F_EQSEL, F_FLOAT8_FLOAT4_OID as F_FLOAT8_FLOAT4};
pub use crate::plan::consts::{F_UNNEST_ANYARRAY, INDEX_VAR, SELF_ITEM_PTR_ATTNO};
pub use crate::plan::consts::{
    QTW_EXAMINE_RTES_BEFORE, QTW_IGNORE_CTE_SUBQUERIES_INT as QTW_IGNORE_CTE_SUBQUERIES,
    QTW_IGNORE_JOINALIASES_INT as QTW_IGNORE_JOINALIASES,
    QTW_IGNORE_RANGE_TABLE_INT as QTW_IGNORE_RANGE_TABLE,
    QTW_IGNORE_RT_SUBQUERIES_INT as QTW_IGNORE_RT_SUBQUERIES,
};
pub use crate::plan::consts::{
    RELKIND_PARTITIONED_TABLE_BYTE as RELKIND_PARTITIONED_TABLE,
    RELKIND_RELATION_BYTE as RELKIND_RELATION, RELOPT_BASEREL_ID as RELOPT_BASEREL,
    RELOPT_JOINREL_ID as RELOPT_JOINREL, RELOPT_OTHER_MEMBER_REL_ID as RELOPT_OTHER_MEMBER_REL,
};
pub use crate::plan::consts::{
    SIFT_AGG_ELEM_PRESENT_ATTNO as SIFT_AGG_ELEM_PRESENT,
    SIFT_AGG_PARAM_ROWS_ID as SIFT_AGG_PARAM_ROWS,
};
use core::ffi::{CStr, c_char, c_int, c_void};
use sift_abi::agg::{
    SAGG_AVG_DISTINCT, SAGG_C_BOOL, SAGG_C_DATUM, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_NONE,
    SAGG_C_TEXT, SAGG_COUNT_DISTINCT, SAGG_COUNT_ROWS, SAGG_COUNT_STAR, SAGG_GROUPING,
    SAGG_SUM_DISTINCT,
};
use sift_abi::pg::{
    BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, JSONBOID, NUMERICOID,
    TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID, VARCHAROID,
};
pub use sift_agg_vexpr::ast::F_COUNT_STAR;
use sift_pg_agg_abi::agg::{
    CSiftAggExt, CSiftAggSpec, CSiftAggXElem, SIFT_AGG_RESID_COLS, SIFT_AGG_XSTREAMS,
    SIFT_STAR_MAX_DIMS,
};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
pub use sift_pg_agg_exec::abi::par::{SAGG_OUT_DIM_HEAP, SAGG_OUT_HEAP, SAGG_OUT_TOTAL};
pub use sift_pg_agg_exec::abi::par::{SIFT_AGG_ROWS_ALL, SIFT_ROWS_MORSELS};
pub use sift_pg_base::abi::consts::AGG_REFUSE_AGGREGATE;
use sift_pg_base::abi::sift_types::SiftColDef;
use sift_pg_base::zero::FromZeros;
pub use sift_plan_ir::rewrite_abi_consts::*;
pub const SIFT_AGG_ARM_TOPN: &[u8] = b"topn\0";
pub const SIFT_AGG_ARM_SEARCH: &[u8] = b"search\0";
pub use sift_pg_agg_exec::abi::win_topn::CSiftStoreSchema;
pub use sift_pg_agg_exec::unnest::leaf::CSiftAggLeaves;
/// C-ABI mirror of `AggPlan` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAggPlan {
    pub root: *mut sift_abi::HostPlannerInfo,
    pub rel: *mut sift_abi::HostRelOptInfo,
    pub pg_input: *mut sift_abi::HostRelOptInfo,
    pub out: *mut sift_abi::HostRelOptInfo,
    pub numeric_fallback: *mut sift_abi::handles::Path,
    pub relid: u32,
    pub index: *mut sift_abi::HostIndexOptInfo,
    pub colrel: *const c_void,
    pub leaves: CSiftAggLeaves,
    pub ops: *const c_void,
    pub is_table: bool,
    pub sch: CSiftStoreSchema,
    pub tab_att: *const i16,
    pub part_leaves: *mut sift_abi::PgList,
    pub spec: CSiftAggSpec,
    pub key_bit: *mut c_int,
    pub cap_aggs: c_int,
    pub cap_funcs: c_int,
    pub scan_tlist: *mut sift_abi::PgList,
    pub scan_lookup: *mut sift_abi::handles::HTAB,
    pub generated: *mut sift_abi::PgList,
    pub generated_loaded: bool,
    pub freg: *mut c_void,
    pub in_filter: bool,
    pub in_filter_case: bool,
    pub pg_derive: bool,
    pub why: u32,
    pub why_at: *mut sift_abi::PgNode,
    pub batch_ok: bool,
    pub xseed: *mut CSiftAggExt,
    pub pair_src: [*mut c_void; SIFT_AGG_RESID_COLS],
    pub dim_rels: *mut sift_abi::PgList,
    pub dim_pexpr: [[*mut c_void; SIFT_STAR_MAX_PAY]; SIFT_STAR_MAX_DIMS],
    pub gen_vars: *mut sift_abi::PgList,
    pub elem_rel: *mut sift_abi::HostRelOptInfo,
    pub elem_ord_attno: c_int,
    pub series_rel: *mut sift_abi::HostRelOptInfo,
    pub pair_doc: i16,
    pub numeric_paths: bool,
    pub check_path_avg: bool,
    pub members: bool,
    pub score_ok: bool,
    pub text: *mut sift_abi::HostIndexOptInfo,
    pub text_quals: *mut sift_abi::PgList,
    pub text_queries: *mut sift_abi::PgList,
    pub sub_qual: *const sift_abi::handles::RestrictInfo,
    pub key_quals: *mut sift_abi::PgList,
    pub batch_quals: *mut sift_abi::PgList,
    pub tests: *mut sift_abi::PgList,
    pub test_dims: *const sift_abi::PgList,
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
    pub cuts: *mut sift_abi::PgList,
    pub lift_rows: f64,
    pub route_why: *const c_char,
    pub no_rewrite: bool,
    pub par_only: bool,
    pub dead_dim_idx: c_int,
    pub dead_dim_startup: f64,
    pub dead_dim_total: f64,
    pub scan: *const c_void,
}
sift_pg_base::from_zeros!(CAggPlan);
impl CAggPlan {
    pub fn zero() -> Self {
        FromZeros::new_zeroed()
    }
}
/// C-ABI mirror of `SiftAggRel` (`src/agg/engine.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggRel {
    pub relid: u32,
    pub reloid: u32,
    pub index: *const sift_abi::HostIndexOptInfo,
    pub colrel: *const c_void,
    pub table: *const CSiftStoreSchema,
    pub ops: *const c_void,
    pub notnull: *const sift_abi::PgBitmapset,
    pub numeric_paths: bool,
    pub int_casts: bool,
}
pub use sift_pg_agg_abi::f2_agg_preagg_core::CSiftAggPgItem;
pub use sift_pg_agg_exec::abi::agg::CSiftAggFunc;
/// C-ABI mirror of `SiftAggCostIn` (`src/agg/ext.h`).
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
/// C-ABI mirror of `SiftAggCompileSnap` (`src/agg/expr/pg.h`).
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
sift_pg_base::from_zeros!(CSiftAggCompileSnap);
/// C-ABI mirror of `SiftAggResolver` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggResolver {
    pub column: *const c_void,
    pub ctx: *mut c_void,
    pub arith_ok: bool,
    pub elem_relid: u32,
}
pub use crate::abi::sift_types::CSiftAggKey;
pub use crate::plan::abi::scope::{
    CSiftScopeLayout, CSiftScopeLayoutDim, CSiftScopeLayoutListCube, CSiftScopeLayoutRollup,
};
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
pub fn agg_vatt_raises(att: i32) -> bool {
    const JF8: i32 = SIFT_AGG_JVIRT_VATT + 2 * SIFT_AGG_JVIRT_SPAN;
    (JF8..SIFT_AGG_JPRES_VATT).contains(&att) || att >= SIFT_AGG_JINT_VATT
}
#[inline]
pub unsafe fn col_def_is_present(d: &SiftColDef) -> bool {
    if d.path.is_null() {
        return false;
    }
    let bytes = unsafe { CStr::from_ptr(d.path) }.to_bytes();
    bytes.len() > 8 && bytes.ends_with(b"#present")
}
#[inline]
pub fn agg_spec_rows_fetch(spec: &CSiftAggSpec) -> bool {
    if spec.out.is_null() || spec.nout <= 0 {
        return false;
    }
    for i in 0..spec.nout as usize {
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
    let x = unsafe { &*ext };
    x.ndims > 0 || x.series.lo > 0
}
#[inline]
pub fn agg_ext_stream(ext: *const CSiftAggExt, stream: i32) -> *const CSiftAggXElem {
    unsafe {
        if stream <= 0 {
            &raw const (*ext).elem
        } else {
            &raw const (*ext).streams[(stream - 1) as usize]
        }
    }
}
#[inline]
pub fn agg_refused_at(p: &mut CAggPlan, why: u32, at: *mut sift_abi::PgNode) -> bool {
    if p.why == AGG_REFUSE_NONE {
        p.why = why;
        p.why_at = at.cast();
    }
    false
}
pub fn agg_kind_distinct(k: u32) -> bool {
    matches!(
        k,
        SAGG_COUNT_DISTINCT | SAGG_SUM_DISTINCT | SAGG_AVG_DISTINCT
    )
}
pub fn agg_kind_reads_column(k: u32) -> bool {
    !matches!(k, SAGG_COUNT_STAR | SAGG_GROUPING | SAGG_COUNT_ROWS)
}
pub fn agg_kind_valued(k: u32) -> bool {
    matches!(k, SAGG_SUM_DISTINCT | SAGG_AVG_DISTINCT)
}
pub fn agg_arg_cmp_type(typid: u32) -> bool {
    matches!(agg_class(typid), SAGG_C_I32 | SAGG_C_I64 | SAGG_C_F64) && typid != NUMERICOID
}
pub fn agg_star_preserves_dim(mode: u32) -> bool {
    matches!(mode, SAGG_J_RIGHT_EQUI | SAGG_J_FULL_EQUI | 10 | 11)
}
pub fn agg_vatt_is_json(att: i32) -> bool {
    att >= SIFT_AGG_JVIRT_VATT
}
pub fn agg_vatt_is_presence(att: i32) -> bool {
    (SIFT_AGG_JPRES_VATT..SIFT_AGG_JPRES_VATT + SIFT_AGG_JVIRT_SPAN).contains(&att)
}
pub fn zero_col() -> CSiftAggCol {
    FromZeros::new_zeroed()
}
pub fn zero_spec() -> CSiftAggSpec {
    FromZeros::new_zeroed()
}
