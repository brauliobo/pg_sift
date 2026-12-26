//! C-ABI mirrors and PostgreSQL / Sift constants for `agg::plan::unnest`.
//!
//! Re-uses existing verified mirrors in `r3_aex_ffi`, `agg_exec_f2_ffi`,
//! `agg2_planner_ffi`, `flip5_agg_exec`, `r3_apc_ffi`, and `sift_abi`.

use core::ffi::{c_char, c_int, c_void};

pub use crate::plan::abi::join::CSiftAggElemRte;
pub use crate::plan::abi::star::{CSiftStarProbe, SIFT_STAR_MAX_PAY};
pub use crate::plan::cost::model::SiftCardStatsView;
pub use crate::plan::scope::route_cache::CSiftAggScopeRoute;
pub use crate::plan::unnest::cursor::CSiftUnnestIn;
pub use sift_abi::col::SIFT_COLD_ASTEXT;
pub use sift_pg_agg_abi::agg::{
    CSiftAggCall, CSiftAggExt, CSiftAggPipe, CSiftAggPipeGate, CSiftAggSpec, CSiftAggXCmp,
    CSiftAggXDim, CSiftAggXElem, CSiftAggXTest, SIFT_AGG_MAX_FCOLS, SIFT_AGG_MAX_KEYS,
    SIFT_AGG_RESID_COLS, SIFT_AGG_XCMPS, SIFT_AGG_XELEM_COLS, SIFT_AGG_XSTREAMS, SIFT_AGG_XTESTS,
    SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS,
};
pub use sift_pg_agg_abi::core_expr_str::{CSiftAggCol, CSiftAggDerive, CSiftVxOut};
pub use sift_pg_agg_abi::core_filter_eval::{CSiftClause, CSiftPred};
pub use sift_pg_agg_abi::exec_unnest_leaf::{CPgInterval, CSiftAggLeaves};
pub use sift_pg_agg_abi::exec_unnest_plan::{CSiftUnDeriveIns, CSiftUnEmit};
pub use sift_pg_agg_abi::exec_unnest_test::CSiftAggStreamIn;
pub use sift_pg_agg_abi::plan_star::CSiftStarDim;
pub use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftStrView, CSiftVec};
pub use sift_pg_agg_exec::consts::SIFT_AGG_MAX_DERIVE;

/* ---- Unnest / Sift constants (verified against C headers) ---- */

pub use crate::abi::consts::SIFT_AGG_ELEM_VATT;
pub use crate::abi::consts::SIFT_AGG_JHELD_VATT;
pub use crate::abi::consts::SIFT_AGG_JPRES_VATT;
pub use crate::abi::consts::SIFT_AGG_JVIRT_SPAN;
pub use crate::abi::consts::SIFT_AGG_JVIRT_VATT;
pub use crate::abi::consts::SIFT_AGG_MAX_COLS;
pub use crate::abi::consts::SIFT_AGG_SCALE_DATUM;
pub use crate::plan::consts::SIFT_AGG_BQ_RELID_INT as SIFT_AGG_BQ_RELID;
pub use crate::plan::consts::SIFT_AGG_ELEM_PRESENT;
pub use crate::plan::consts::SIFT_AGG_JOINED_DIM;
pub use crate::plan::consts::SIFT_AGG_PGX_RELID;
pub use sift_pg_agg_exec::consts::SIFT_AGG_MAX_CASE;
pub use sift_pg_agg_exec::consts::SIFT_AGG_ORD_LEAF;
pub use sift_pg_agg_exec::consts::SIFT_AGG_XFLAG_VATT;
pub const SIFT_AGG_XPARTS: usize = 8;
pub use crate::plan::consts::SIFT_AGG_UNIQUE_KEYS;
pub use sift_abi::agg::UNNEST_BATCH_SIZE as SIFT_UN_BATCH;
pub use sift_pg_agg_exec::vexpr::types::SIFT_VEXPR_MAX_REGS;
pub const SIFT_UN_SLOTS: usize = SIFT_VEXPR_MAX_REGS + SIFT_AGG_XELEM_COLS;
pub use crate::abi::consts::SIFT_VEC_ALIGN;
pub use crate::abi::consts::SIFT_VEC_PAD;
pub use crate::plan::consts::SIFT_GATHER_NONE;
pub use sift_pg_f2_storage::consts::SIFT_DATEBIN_MONTH;
pub const SIFT_DATEBIN_MONTH_DAY_MIN: i32 = -2_451_000;
pub const SIFT_DATEBIN_MONTH_DAY_MAX: i32 = 106_751_000;
pub const SIFT_TWO_CELLS_MAX_AGGS: usize = 64;
pub use sift_abi::agg::SIFT_TWO_BIN_MAX_CLAUSES;
pub const SIFT_TWO_EXT_MAGIC: u32 = 0x5457_4F32;
pub use crate::abi::consts::SIFT_CSTAT_HAS_NDV;
pub use crate::plan::consts::SIFT_FUSED_MAX_ARMS_INT as SIFT_FUSED_MAX_ARMS;
pub use crate::plan::consts::SIFT_OPEN_OPS;

pub use crate::abi::consts::SAGG_SRC_ATTR;
pub use crate::abi::consts::SAGG_SRC_DIM;
pub use crate::abi::consts::SAGG_SRC_ELEM;

pub use crate::abi::consts::SAGG_E_RECORDSET;
pub use crate::plan::consts::SAGG_E_UNNEST;
pub const SAGG_E_PATH: u32 = 2;
pub use crate::abi::consts::SAGG_E_ELEMS_TEXT;
pub use crate::plan::consts::SAGG_E_OBJECT_KEYS;
pub const SAGG_E_ELEMS_INT: u32 = 5;
pub use crate::plan::consts::SAGG_E_EACH;
pub use crate::plan::consts::SAGG_E_EACH_TEXT;
pub use sift_planner::r3_fuse::SAGG_E_MEMBERS;

pub const SAGG_V_NONE: u32 = 0;
pub const SAGG_V_TEXT: u32 = 1;
pub use sift_abi::agg::SAGG_V_RAW;
pub const SAGG_V_CAST: u32 = 3;
pub const SAGG_V_NUMBER: u32 = 4;
pub const SAGG_V_NUMERIC: u32 = 5;
pub use sift_abi::agg::SAGG_V_INT2;

pub use crate::abi::consts::SAGG_J_INNER_EQUI;
pub use crate::abi::consts::SAGG_J_LEFT_EQUI;

pub use crate::plan::consts::SAGG_JX_VALUE_ID as SAGG_JX_VALUE;
pub use sift_abi::agg::JSON_EXTRACT_RAISES as SAGG_JX_RAISES;

pub use crate::abi::consts::SVD_PG_EXPR;

pub use sift_abi::agg::ELEMENT_VALUE as SIFT_ELEM_KIND_VALUE;
pub const SIFT_ELEM_KIND_JNULL: i64 = 7;

pub use crate::abi::consts::AGG_REFUSE_COST;
pub use crate::abi::consts::AGG_REFUSE_NONE;
pub use crate::plan::consts::AGG_REFUSE_WHERE;

pub use crate::abi::consts::SPK_INT;
pub use crate::abi::consts::SPK_STR;
pub use crate::abi::consts::SPO_NOT_NULL;
pub use crate::plan::consts::SPO_EQ;

pub const SIFT_UN_FN_JOIN: u32 = 0;
pub const SIFT_UN_FN_EXISTS: u32 = 1;
pub const SIFT_UN_FN_GROUPS: u32 = 2;

pub use crate::plan::consts::SIFT_MUNIT_MONTH_ID as SIFT_MUNIT_MONTH;
pub const SIFT_MUNIT_DAY: u32 = 3;
pub const SIFT_MUNIT_WEEK: u32 = 4;

pub use sift_abi::agg::FACT_COUNT as STWO_AGG_FACT_COUNT;
pub const STWO_AGG_DIM_COUNT: u32 = 2;
pub const STWO_AGG_FACT_NONNULL: u32 = 3;
pub const STWO_AGG_ELEM_CNT_STAR: u32 = 8;
pub const STWO_AGG_BIN_COUNT: u32 = 10;
pub const STWO_AGG_DIST_ATTR: u32 = 11;
pub const STWO_AGG_GROUPING: u32 = 12;

pub use sift_abi::agg::STWO_BOP_IS_NULL;
pub use sift_abi::agg::STWO_BOP_NOT_NULL;

pub const STWO_KEY_ELEM: u8 = 1;
pub use sift_pg_f2_storage::consts::STWO_KEY_RDIM_PAY;
pub const STWO_KEY_MONTH: u8 = 3;
pub const STWO_KEY_SHIFTED_MONTH: u8 = 4;
pub const STWO_KEY_ATTR: u8 = 5;
pub const STWO_KEY_DIM: u8 = 6;
pub const STWO_KEY_JEXPR: u8 = 7;
pub const STWO_KEY_DERIVE: u8 = 8;
pub use sift_pg_agg_exec::two::abi::STWO_KEY_CONST;
pub use sift_pg_f2_storage::consts::STWO_KEY_SPINE;

/* ---- PostgreSQL OID / enum constants ---- */

pub use crate::plan::consts::DEFAULT_COLLATION_OID;
pub const BOOLEAN_EQUAL_OPERATOR: u32 = 91;
pub use crate::plan::consts::BOOL_BTREE_FAM_OID;
pub use crate::plan::consts::INTEGER_BTREE_FAM_OID;
pub use crate::plan::consts::TEXT_BTREE_FAM_OID;
pub const OID_ARRAY_OVERLAP_OP: u32 = 2750;
pub const OID_ARRAY_CONTAINS_OP: u32 = 2751;
pub const OID_ARRAY_CONTAINED_OP: u32 = 2752;

pub use crate::abi::consts::F_TEXTEQ;
pub const F_DATE_LT: u32 = 1087;
pub const F_DATE_LE: u32 = 1088;
pub const F_DATE_GT: u32 = 1089;
pub const F_DATE_GE: u32 = 1090;
pub use crate::abi::consts::F_DATE_TIMESTAMP;
pub use crate::abi::consts::F_DATE_TIMESTAMPTZ;
pub use crate::abi::consts::F_DATE_TRUNC_TEXT_TIMESTAMP;
pub use crate::abi::consts::F_DATE_TRUNC_TEXT_TIMESTAMPTZ;
pub use crate::abi::consts::F_JSONB_BUILD_OBJECT_ANY;
pub use crate::abi::consts::F_TIMESTAMP_DATE;
pub use crate::abi::consts::F_TIMESTAMPTZ_DATE;
pub use crate::plan::consts::F_COUNT_ANY;
pub use crate::plan::consts::F_DATE_MII;
pub use crate::plan::consts::F_DATE_PART_TEXT_DATE;
pub use crate::plan::consts::F_DATE_PART_TEXT_TIMESTAMP;
pub use crate::plan::consts::F_DATE_PART_TEXT_TIMESTAMPTZ;
pub use crate::plan::consts::F_DATE_PL_INTERVAL;
pub use crate::plan::consts::F_DATE_PLI;
pub use crate::plan::consts::F_FLOAT8_JSONB;
pub use crate::plan::consts::F_INTEGER_PL_DATE;
pub use crate::plan::consts::F_INTERVAL_PL_DATE;
pub use crate::plan::consts::F_JSONB_ARRAY_ELEMENTS_OID as F_JSONB_ARRAY_ELEMENTS;
pub use crate::plan::consts::F_JSONB_ARRAY_ELEMENTS_TEXT_OID as F_JSONB_ARRAY_ELEMENTS_TEXT;
pub use crate::plan::consts::F_JSONB_EACH_OID as F_JSONB_EACH;
pub use crate::plan::consts::F_JSONB_OBJECT_FIELD;
pub use crate::plan::consts::F_JSONB_OBJECT_FIELD_TEXT;
pub use crate::plan::consts::F_JSONB_TO_RECORDSET_OID as F_JSONB_TO_RECORDSET;
pub use crate::plan::consts::F_JSONB_TYPEOF;
pub use crate::plan::consts::F_NUMERIC_JSONB;
pub use crate::plan::consts::F_UNNEST_ANYARRAY;
pub const F_JSONB_OBJECT_KEYS: u32 = 3931;
pub use crate::plan::consts::F_JSONB_EACH_TEXT_OID as F_JSONB_EACH_TEXT;
pub use crate::plan::consts::F_JSONB_EXTRACT_PATH_TEXT;
pub use crate::plan::consts::F_JSONB_PATH_EXISTS;
pub use crate::plan::consts::F_JSONB_PATH_EXISTS_OPR;
pub const F_JSONB_NE: u32 = 4038;
pub use crate::plan::consts::F_EXTRACT_TEXT_DATE;
pub use crate::plan::consts::F_EXTRACT_TEXT_TIMESTAMP;
pub use crate::plan::consts::F_EXTRACT_TEXT_TIMESTAMPTZ;
pub use crate::plan::consts::F_JSONB_CONTAINED;
pub use crate::plan::consts::F_JSONB_CONTAINS;
pub use crate::plan::consts::F_JSONB_EQ;
pub use crate::plan::consts::F_JSONB_EXISTS;
pub use crate::plan::consts::F_JSONB_EXISTS_ALL;
pub use crate::plan::consts::F_JSONB_EXISTS_ANY;

pub use crate::plan::consts::INDEX_VAR_INT as INDEX_VAR;
pub use crate::plan::consts::INNER_VAR_INT as INNER_VAR;
pub use crate::plan::consts::OUTER_VAR_INT as OUTER_VAR;

pub use crate::abi::consts::{
    PVC_INCLUDE_AGGREGATES, PVC_RECURSE_AGGREGATES, PVC_RECURSE_PLACEHOLDERS,
    PVC_RECURSE_WINDOWFUNCS,
};
pub use crate::plan::consts::QTW_EXAMINE_RTES_BEFORE;
pub const MCXT_ALLOC_ZERO: i32 = 0x04;

pub use crate::plan::consts::JOIN_INNER_INT as JOIN_INNER;
pub use crate::plan::consts::JOIN_LEFT_INT as JOIN_LEFT;
pub use crate::plan::consts::JOIN_SEMI_INT as JOIN_SEMI;

pub use crate::plan::consts::RTE_CTE_INT as RTE_CTE;
pub use crate::plan::consts::RTE_FUNCTION_INT as RTE_FUNCTION;
pub use crate::plan::consts::RTE_RELATION_INT as RTE_RELATION;
pub use crate::plan::consts::RTE_SUBQUERY_INT as RTE_SUBQUERY;

pub use crate::plan::consts::RELOPT_BASEREL_INT as RELOPT_BASEREL;
pub use crate::plan::consts::RELOPT_JOINREL_INT as RELOPT_JOINREL;

pub use crate::plan::consts::RELKIND_MATVIEW_INT as RELKIND_MATVIEW;
pub use crate::plan::consts::RELKIND_PARTITIONED_TABLE_INT as RELKIND_PARTITIONED_TABLE;
pub use crate::plan::consts::RELKIND_RELATION_INT as RELKIND_RELATION;

pub use crate::plan::consts::CMD_SELECT_INT as CMD_SELECT;
pub use crate::plan::consts::PARAM_EXEC_INT as PARAM_EXEC;
pub use crate::plan::consts::PARAM_EXTERN_INT as PARAM_EXTERN;
pub const PARAM_SUBLINK: i32 = 2;

pub use crate::plan::consts::AND_EXPR_INT as AND_EXPR;
pub use crate::plan::consts::NOT_EXPR;
pub use crate::plan::consts::OR_EXPR_INT as OR_EXPR;

pub use crate::plan::consts::IS_NOT_NULL;
pub use crate::plan::consts::IS_NULL_INT as IS_NULL;

pub use crate::plan::consts::IS_TRUE;
pub const IS_FALSE: i32 = 2;
pub const IS_NOT_UNKNOWN: i32 = 5;

pub use crate::plan::consts::ANY_SUBLINK;
pub use crate::plan::consts::ARRAY_SUBLINK_INT as ARRAY_SUBLINK;
pub use crate::plan::consts::EXISTS_SUBLINK;

pub const COERCE_IMPLICIT_CAST: i32 = 2;
pub const PROVOLATILE_VOLATILE: i32 = b'v' as i32;
pub use crate::plan::consts::LIMIT_OPTION_COUNT_INT as LIMIT_OPTION_COUNT;
pub const JSONPATH_LAX: u32 = 0x8000_0000;

pub use sift_pg_col::shred::pg::JBV_BINARY;
pub use sift_pg_col::shred::pg::JBV_BOOL;
pub use sift_pg_col::shred::pg::JBV_NULL;
pub use sift_pg_col::shred::pg::JBV_NUMERIC;
pub use sift_pg_col::shred::pg::JBV_STRING;

pub use sift_abi::pg::WJB_BEGIN_OBJECT;
pub use sift_abi::pg::WJB_END_OBJECT;
pub use sift_abi::pg::WJB_VALUE;
pub use sift_pg_col::common::WJB_ELEM;
pub use sift_pg_col::common::WJB_KEY;

/* Normalized JsonPathItemType from un_exec_json_jp */
pub const UN_JPI_ROOT: i32 = 1;
pub const UN_JPI_KEY: i32 = 2;
pub const UN_JPI_ANY_ARRAY: i32 = 3;
pub const UN_JPI_FILTER: i32 = 4;
pub const UN_JPI_NOT: i32 = 5;
pub const UN_JPI_AND: i32 = 6;
pub const UN_JPI_OR: i32 = 7;

/* ---- Sift C-ABI mirrors not yet in other modules ---- */

/// C-ABI mirror of `SiftUnColumn` (`src/agg/unnest/pairs.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftUnColumn {
    pub r#type: u32,
    pub month: bool,
    pub nan_refused: bool,
}

/// C-ABI mirror of `SiftUnLayout` (`src/agg/unnest/pairs.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftUnLayout {
    pub cols: *const CSiftUnColumn,
    pub etype: *const u32,
    pub ndims: c_int,
    pub index: Option<unsafe extern "C" fn(*mut c_void, *const CSiftAggCol, bool) -> c_int>,
    pub arg: *mut c_void,
}

/// C-ABI mirror of `SiftUnArith` (`src/agg/unnest/pairs.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftUnArith {
    pub nin: c_int,
    pub r#in: [c_int; SIFT_AGG_MAX_CASE + 1],
    pub f64: [bool; SIFT_AGG_MAX_CASE + 1],
}

/// C-ABI mirror of `SiftUnPairBuf` (`src/agg/unnest/pairs.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftUnPairBuf {
    pub rs: *mut c_void,
    pub own: *mut c_void,
    pub str_cx: *mut c_void,
    pub typlen: [i16; SIFT_AGG_XELEM_COLS],
}

pub use sift_pg_agg_exec::shared::f2_two_core::CSiftAggPgIn;

pub use sift_pg_agg_exec::shared::f2_preagg_core::CSiftAggPgItem;

/// C-ABI mirror of `SiftTwoBinPred` (`src/agg/unnest/cells.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTwoBinPred {
    pub ecol: c_int,
    pub nclauses: c_int,
    pub is_or: bool,
    pub want_nonnull: bool,
    pub op: [u8; SIFT_TWO_BIN_MAX_CLAUSES],
    pub val: [f64; SIFT_TWO_BIN_MAX_CLAUSES],
}

/// C-ABI mirror of `SiftTwoAggMap` (`src/agg/unnest/cells.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTwoAggMap {
    pub src: u32,
    pub ecol: c_int,
    pub inner_key: c_int,
    pub has_bin: bool,
    pub map_only_bin: bool,
    pub bin: CSiftTwoBinPred,
}

/// C-ABI mirror of `SiftTwoCellsPlan` (`src/agg/unnest/cells.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTwoCellsPlan {
    pub inner_elem_dims: u64,
    pub outer_dims: u64,
    pub key_ecol: [c_int; SIFT_AGG_MAX_KEYS],
    pub month_key_idx: c_int,
    pub rewrite_dist_id: u64,
    pub naggs: c_int,
    pub agg: [CSiftTwoAggMap; SIFT_TWO_CELLS_MAX_AGGS],
}

/// C-ABI mirror of `SiftTwoKeyPlan` (`src/agg/unnest/cells_two.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTwoKeyPlan {
    pub kind: u8,
    pub idx: c_int,
    pub dim: c_int,
    pub pay: c_int,
    pub attno: i16,
}

/// C-ABI mirror of `SiftTwoDeadLookupPlan` (`src/agg/unnest/cells_two.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTwoDeadLookupPlan {
    pub lookup_relid: u32,
    pub out_attnum: [i16; SIFT_STAR_MAX_PAY],
    pub key_attnum: [i16; SIFT_STAR_MAX_KEYS],
    pub out_slot: [i16; SIFT_STAR_MAX_PAY],
    pub key_slot: [i16; SIFT_STAR_MAX_KEYS],
    pub static_quals: *mut c_void,
    pub unique_keys: *mut c_void,
    pub has_limit_one: bool,
    pub parameterized: bool,
}

/// C-ABI mirror of `SiftTwoDeadLookup` (`src/agg/unnest/cells_two.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTwoDeadLookup {
    pub key: [CSiftAggCol; SIFT_STAR_MAX_KEYS],
    pub key_mask: u32,
    pub raw_elem_cols: u64,
    pub resid_dead_pay: [i8; SIFT_AGG_XELEM_COLS],
    pub jexpr_dead_pay: *mut i8,
    pub dim_states: *const c_void,
    pub plan: CSiftTwoDeadLookupPlan,
}

/// C-ABI mirror of `SiftTwoExtPlan` (`src/agg/unnest/cells_two.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTwoExtPlan {
    pub base: CSiftTwoCellsPlan,
    pub magic: u32,
    pub keys: [CSiftTwoKeyPlan; SIFT_AGG_MAX_KEYS],
    pub n_spine_keys: c_int,
    pub spine_keys: [CSiftTwoKeyPlan; SIFT_STAR_MAX_KEYS],
    pub has_month: bool,
    pub month_shifted: bool,
    pub month_unit: u32,
    pub month_date_col: CSiftAggCol,
    pub month_date_rcol: c_int,
    pub month_iv_pay: c_int,
    pub month_const_iv: CPgInterval,
    pub mapped_elem_quals: *mut c_void,
    pub mapped_elem_where_cols: u64,
    pub mapped_elem_multi_in_cols: u64,
    pub elem_where_cols: u64,
    pub elem_where_multi_cols: u64,
    pub elem_notnull_cols: u64,
    pub filter_ecol: c_int,
    pub agg_fclause: [c_int; SIFT_TWO_CELLS_MAX_AGGS],
    pub mapping_entity_dim: c_int,
    pub lookup_dims: u32,
    pub lookup_group_pay: [u32; SIFT_STAR_MAX_DIMS],
    pub lookup_common_pay: [u32; SIFT_STAR_MAX_DIMS],
    pub bail_no_cube: bool,
    pub data_bailed: *mut bool,
    pub jexpr_keys: *mut c_void,
    pub derive_mask: u32,
    pub spine_hash: *mut c_void,
    pub arm_desc: *mut c_void,
    pub outer_inputs: *const c_void,
    pub spine_cell_keys: *const c_void,
    pub nconsts: c_int,
    pub consts: [*const c_void; SIFT_AGG_MAX_KEYS + SIFT_STAR_MAX_KEYS],
    pub dead_left_dim: c_int,
    pub dead_lookup: CSiftTwoDeadLookup,
    pub mapped_raw_leaf: c_int,
    pub mapped_notnull_elem_mask: u64,
    pub mapped_null_elem_mask: u64,
    pub njexpr: c_int,
    pub jexpr_elem_slot: *mut i8,
    pub pair_disjoint_ecol: c_int,
    pub pair_rollup_ok: bool,
    pub pair_ok_grans: *mut c_void,
    pub pair_check_grans: *mut c_void,
    pub jexpr_cache: *mut *mut c_void,
}

/// C-ABI mirror of `SiftAggPathBound` (`src/agg/unnest/path.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggPathBound {
    pub stream: c_int,
    pub slot: c_int,
    pub value: f64,
}

pub use crate::abi::sift_types::CSiftAggKey;

pub use sift_pg_agg_abi::input::CSiftAggInCol;
/// C-ABI mirror of `Lit` (`src/agg/jsonpath.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLit {
    pub kind: c_char,
    pub s: *const c_char,
    pub len: c_int,
    pub num: *mut c_void,
    pub b: bool,
}

/// C-ABI mirror of `SiftAggExistsSplit` (`src/agg/exists_plan.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggExistsSplit {
    pub sp: *const c_void,
    pub inner: *const c_void,
    pub cx: *const c_void,
}

pub use crate::plan::abi::join::CSiftAggExistsTestDim;

/// Inline helpers matching C headers (`agg/vclass.h`, `agg/ext.h`, `agg/engine.h`).
#[inline]
pub fn vatt_is_json(attno: c_int) -> bool {
    attno >= SIFT_AGG_JVIRT_VATT && attno < SIFT_AGG_JVIRT_VATT + 6 * SIFT_AGG_JVIRT_SPAN
}

#[inline]
pub fn vatt_is_presence(attno: c_int) -> bool {
    attno >= SIFT_AGG_JPRES_VATT && attno < SIFT_AGG_JPRES_VATT + SIFT_AGG_JVIRT_SPAN
}

#[inline]
pub fn vatt_is_held(attno: c_int) -> bool {
    attno >= SIFT_AGG_JHELD_VATT && attno < SIFT_AGG_JHELD_VATT + SIFT_AGG_JVIRT_SPAN
}

#[inline]
pub fn vatt_col(attno: c_int, orig_attno: c_int, typid: u32, scale: c_int) -> CSiftAggCol {
    let span = SIFT_AGG_JVIRT_SPAN;
    let base = SIFT_AGG_JVIRT_VATT;
    let rel = attno - base;
    let lane = rel / span;
    let leaf = rel % span;
    let mut c = CSiftAggCol::zeroed();
    c.attno = orig_attno;
    c.typid = typid;
    c.scale = scale;
    c.src = SAGG_SRC_ATTR;
    if lane == 0 {
        c.jleaf = leaf + 1;
    } else if lane == 1 {
        c.jleaf = leaf + 1;
        c.jsonb_cast = true;
    } else if lane == 2 {
        c.jleaf = leaf + 1;
        c.jtype = true;
    } else if lane == 3 {
        c.jleaf = leaf + 1;
        c.jint = true;
    } else if lane == 4 {
        c.jleaf = leaf + 1;
        c.jtype = true;
    } else if lane == 5 {
        c.jleaf = leaf + 1;
        c.jint = true;
    }
    c
}

#[inline]
pub fn col_is_flag(c: &CSiftAggCol) -> bool {
    c.src == SAGG_SRC_ATTR
        && c.derive == 0
        && c.jleaf == 0
        && c.attno >= SIFT_AGG_XFLAG_VATT
        && c.attno < SIFT_AGG_XFLAG_VATT + SIFT_AGG_XTESTS as c_int
}

#[inline]
pub fn elem_ord_slot(e: &CSiftAggXElem) -> c_int {
    let n = (e.ncols as usize).min(SIFT_AGG_XELEM_COLS);
    for c in 0..n {
        if e.col_leaf[c] == SIFT_AGG_ORD_LEAF {
            return c as c_int;
        }
    }
    -1
}

#[inline]
pub fn ext_stream(x: &CSiftAggExt, s: c_int) -> &CSiftAggXElem {
    if s == 0 {
        &x.elem
    } else {
        &x.streams[(s - 1) as usize]
    }
}

#[inline]
pub fn ext_stream_mut(x: &mut CSiftAggExt, s: c_int) -> &mut CSiftAggXElem {
    if s == 0 {
        &mut x.elem
    } else {
        &mut x.streams[(s - 1) as usize]
    }
}

#[inline]
pub fn xdim_key_is_col(d: &CSiftAggXDim, k: usize) -> bool {
    d.kx[k] == 0
}

#[inline]
pub fn spec_fvec(spec: &CSiftAggSpec) -> c_int {
    let mut n = 2 * spec.naggs;
    let naggs = spec.naggs.max(0) as usize;
    for j in 0..naggs {
        // SAFETY: caller provides valid `spec.agg` for `naggs`.
        n += unsafe { (*spec.agg.add(j)).nxcols };
    }
    n
}

#[inline]
pub fn spec_nvec(spec: &CSiftAggSpec) -> c_int {
    spec_fvec(spec) + spec.nfcols
}

#[inline]
pub fn key_bin_idx(spec: &CSiftAggSpec, key_idx: c_int) -> Option<usize> {
    let nb = (spec.nbins.max(0) as usize).min(SIFT_AGG_MAX_KEYS);
    (0..nb).find(|&b| spec.bin[b].key == key_idx)
}

#[inline]
pub fn kind_distinct(kind: u32) -> bool {
    kind == sift_abi::agg::SAGG_COUNT_DISTINCT
        || kind == sift_abi::agg::SAGG_SUM_DISTINCT
        || kind == sift_abi::agg::SAGG_AVG_DISTINCT
}

#[inline]
pub fn distinct_fusable(a: &CSiftAggCall) -> bool {
    a.kind == sift_abi::agg::SAGG_COUNT_DISTINCT && a.fclause > 0 && a.nxcols == 0
}

#[inline]
pub fn col_class(c: &CSiftAggCol) -> u32 {
    if c.scale > 0 {
        return sift_abi::agg::SAGG_C_I64;
    }
    if c.scale == SIFT_AGG_SCALE_DATUM {
        return sift_abi::agg::SAGG_C_DATUM;
    }
    crate::hooks::agg_class_of_oid(c.typid)
}

#[inline]
pub fn unnest_class(typid: u32) -> u32 {
    if typid == sift_abi::pg::BPCHAROID {
        sift_abi::agg::SAGG_C_TEXT
    } else if typid == sift_abi::pg::NUMERICOID {
        sift_abi::agg::SAGG_C_I64
    } else {
        crate::hooks::agg_class_of_oid(typid)
    }
}

impl CSiftAggElemRte {
    #[inline]
    pub const fn zeroed() -> Self {
        Self {
            r#fn: 0,
            array: core::ptr::null(),
            base: core::ptr::null(),
            key: core::ptr::null(),
            elem: 0,
            ord_attno: 0,
            names: core::ptr::null_mut(),
            types: core::ptr::null_mut(),
            kinds: core::ptr::null_mut(),
        }
    }
}

#[inline]
pub fn sift_vec_zero() -> CSiftVec {
    // SAFETY: `CSiftVec` is pure POD pointers/integers/booleans.
    let mut v: CSiftVec = unsafe { core::mem::zeroed() };
    v.dense = true;
    v
}

#[inline]
pub fn sift_vec_dense(data: *mut c_void, valid: *mut u64, len: u16, ty: u32) -> CSiftVec {
    let mut v = sift_vec_zero();
    v.data = data;
    v.valid = valid;
    v.len = len;
    v.r#type = ty;
    v
}

#[inline]
pub fn pgexpr_item_zero() -> CSiftAggPgItem {
    CSiftAggPgItem {
        expr: core::ptr::null_mut(),
        restype: 0,
        nin: 0,
        col: [CSiftAggCol::zeroed(); SIFT_AGG_MAX_COLS],
    }
}

#[inline]
pub fn batch_sel_zero(n_raw: u16) -> CSiftBatchSel {
    // SAFETY: `CSiftBatchSel` is pure POD integers/booleans.
    let mut bs: CSiftBatchSel = unsafe { core::mem::zeroed() };
    bs.n_raw = n_raw;
    bs
}

#[inline]
pub fn f6_op_req_zero() -> crate::plan::common::SiftRsF6OpReq {
    // SAFETY: `SiftRsF6OpReq` is pure POD scalars/pointers.
    unsafe { core::mem::zeroed() }
}
