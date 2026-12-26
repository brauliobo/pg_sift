//! C-ABI mirrors and PostgreSQL / Sift constants for `agg::plan::unnest`.
//!
//! Re-uses existing verified mirrors in `r3_aex_ffi`, `agg_exec_f2_ffi`,
//! `agg2_planner_ffi`, `flip5_agg_exec`, `r3_apc_ffi`, and `sift_abi`.

use core::ffi::{c_char, c_int, c_void};

pub(crate) use crate::agg::plan::abi::join::CSiftAggElemRte;
pub(crate) use crate::agg::plan::abi::star::{CSiftStarDim, CSiftStarProbe, SIFT_STAR_MAX_PAY};
pub(crate) use crate::agg::plan::cost::model::SiftCardStatsView;
pub(crate) use crate::agg::plan::scope::route_cache::CSiftAggScopeRoute;
pub(crate) use crate::agg::plan::unnest::cursor::CSiftUnnestIn;
pub(crate) use crate::agg_exec_f2_ffi::expr_str::{CSiftAggCol, CSiftAggDerive, CSiftVxOut};
pub(crate) use crate::agg_exec_f2_ffi::{CSiftBatchSel, CSiftStrView, CSiftVec};
pub(crate) use crate::agg1_exec_ffi::SIFT_AGG_MAX_DERIVE;
pub(crate) use crate::flip5_agg_exec::filter_eval::{CSiftClause, CSiftPred};
pub(crate) use crate::r3_aex_ffi::agg_abi::{
    CSiftAggCall, CSiftAggExt, CSiftAggPipe, CSiftAggPipeGate, CSiftAggSpec, CSiftAggXCmp,
    CSiftAggXDim, CSiftAggXElem, CSiftAggXTest, SIFT_AGG_MAX_FCOLS, SIFT_AGG_MAX_KEYS,
    SIFT_AGG_RESID_COLS, SIFT_AGG_XCMPS, SIFT_AGG_XELEM_COLS, SIFT_AGG_XSTREAMS, SIFT_AGG_XTESTS,
    SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS,
};
pub(crate) use crate::r3_aex_ffi::unnest_leaf_ffi::{CPgInterval, CSiftAggLeaves};
pub(crate) use crate::r3_aex_ffi::unnest_plan_ffi::{CSiftUnDeriveIns, CSiftUnEmit};
pub(crate) use crate::r3_aex_ffi::unnest_test::CSiftAggStreamIn;
pub(crate) use sift_abi::col::SIFT_COLD_ASTEXT;

/* ---- Unnest / Sift constants (verified against C headers) ---- */

pub(crate) use crate::abi::consts::SIFT_AGG_MAX_COLS;
pub(crate) const SIFT_AGG_MAX_CASE: usize = 4;
pub(crate) use crate::agg::plan::consts::SIFT_AGG_PGX_RELID;
pub(crate) const SIFT_AGG_BQ_RELID: i32 = 1;
pub(crate) use crate::abi::consts::SIFT_AGG_SCALE_DATUM;
pub(crate) const SIFT_AGG_XFLAG_VATT: i32 = 3 << 12;
pub(crate) use crate::abi::consts::SIFT_AGG_ELEM_VATT;
pub(crate) const SIFT_AGG_ELEM_PRESENT: i32 = SIFT_AGG_ELEM_VATT - 1;
pub(crate) use crate::abi::consts::SIFT_AGG_JHELD_VATT;
pub(crate) use crate::abi::consts::SIFT_AGG_JPRES_VATT;
pub(crate) use crate::abi::consts::SIFT_AGG_JVIRT_SPAN;
pub(crate) use crate::abi::consts::SIFT_AGG_JVIRT_VATT;
pub(crate) const SIFT_AGG_ORD_LEAF: c_int = -2;
pub(crate) use crate::agg::plan::consts::SIFT_AGG_JOINED_DIM;
pub(crate) const SIFT_AGG_XPARTS: usize = 8;
pub(crate) const SIFT_AGG_UNIQUE_KEYS: usize = 32;
pub(crate) const SIFT_VEXPR_MAX_REGS: usize = 16;
pub(crate) const SIFT_UN_BATCH: usize = 1024;
pub(crate) const SIFT_UN_SLOTS: usize = SIFT_VEXPR_MAX_REGS + SIFT_AGG_XELEM_COLS;
pub(crate) use crate::abi::consts::SIFT_VEC_ALIGN;
pub(crate) use crate::abi::consts::SIFT_VEC_PAD;
pub(crate) use crate::agg::plan::consts::SIFT_GATHER_NONE;
pub(crate) const SIFT_DATEBIN_MONTH: i64 = -1;
pub(crate) const SIFT_DATEBIN_MONTH_DAY_MIN: i32 = -2_451_000;
pub(crate) const SIFT_DATEBIN_MONTH_DAY_MAX: i32 = 106_751_000;
pub(crate) const SIFT_TWO_CELLS_MAX_AGGS: usize = 64;
pub(crate) const SIFT_TWO_BIN_MAX_CLAUSES: usize = 4;
pub(crate) const SIFT_TWO_EXT_MAGIC: u32 = 0x5457_4F32;
pub(crate) use crate::abi::consts::SIFT_CSTAT_HAS_NDV;
pub(crate) const SIFT_FUSED_MAX_ARMS: i32 = 64;
pub(crate) use crate::agg::plan::consts::SIFT_OPEN_OPS;

pub(crate) use crate::abi::consts::SAGG_SRC_ATTR;
pub(crate) use crate::abi::consts::SAGG_SRC_DIM;
pub(crate) use crate::abi::consts::SAGG_SRC_ELEM;

pub(crate) use crate::abi::consts::SAGG_E_RECORDSET;
pub(crate) use crate::agg::plan::consts::SAGG_E_UNNEST;
pub(crate) const SAGG_E_PATH: u32 = 2;
pub(crate) use crate::abi::consts::SAGG_E_ELEMS_TEXT;
pub(crate) use crate::agg::plan::consts::SAGG_E_OBJECT_KEYS;
pub(crate) const SAGG_E_ELEMS_INT: u32 = 5;
pub(crate) const SAGG_E_MEMBERS: u32 = 6;
pub(crate) use crate::agg::plan::consts::SAGG_E_EACH;
pub(crate) use crate::agg::plan::consts::SAGG_E_EACH_TEXT;

pub(crate) const SAGG_V_NONE: u32 = 0;
pub(crate) const SAGG_V_TEXT: u32 = 1;
pub(crate) const SAGG_V_RAW: u32 = 2;
pub(crate) const SAGG_V_CAST: u32 = 3;
pub(crate) const SAGG_V_NUMBER: u32 = 4;
pub(crate) const SAGG_V_NUMERIC: u32 = 5;
pub(crate) const SAGG_V_INT2: u32 = 6;

pub(crate) use crate::abi::consts::SAGG_J_INNER_EQUI;
pub(crate) use crate::abi::consts::SAGG_J_LEFT_EQUI;

pub(crate) const SAGG_JX_VALUE: u32 = 1;
pub(crate) const SAGG_JX_RAISES: u32 = 2;

pub(crate) use crate::abi::consts::SVD_PG_EXPR;

pub(crate) const SIFT_ELEM_KIND_VALUE: i64 = 1;
pub(crate) const SIFT_ELEM_KIND_JNULL: i64 = 7;

pub(crate) use crate::abi::consts::AGG_REFUSE_COST;
pub(crate) use crate::abi::consts::AGG_REFUSE_NONE;
pub(crate) use crate::agg::plan::consts::AGG_REFUSE_WHERE;

pub(crate) use crate::abi::consts::SPK_INT;
pub(crate) use crate::abi::consts::SPK_STR;
pub(crate) use crate::abi::consts::SPO_NOT_NULL;
pub(crate) use crate::agg::plan::consts::SPO_EQ;

pub(crate) const SIFT_UN_FN_JOIN: u32 = 0;
pub(crate) const SIFT_UN_FN_EXISTS: u32 = 1;
pub(crate) const SIFT_UN_FN_GROUPS: u32 = 2;

pub(crate) const SIFT_MUNIT_MONTH: u32 = 0;
pub(crate) const SIFT_MUNIT_DAY: u32 = 3;
pub(crate) const SIFT_MUNIT_WEEK: u32 = 4;

pub(crate) const STWO_AGG_FACT_COUNT: u32 = 1;
pub(crate) const STWO_AGG_DIM_COUNT: u32 = 2;
pub(crate) const STWO_AGG_FACT_NONNULL: u32 = 3;
pub(crate) const STWO_AGG_ELEM_CNT_STAR: u32 = 8;
pub(crate) const STWO_AGG_BIN_COUNT: u32 = 10;
pub(crate) const STWO_AGG_DIST_ATTR: u32 = 11;
pub(crate) const STWO_AGG_GROUPING: u32 = 12;

pub(crate) const STWO_BOP_IS_NULL: u8 = 0;
pub(crate) const STWO_BOP_NOT_NULL: u8 = 1;

pub(crate) const STWO_KEY_ELEM: u8 = 1;
pub(crate) const STWO_KEY_RDIM_PAY: u8 = 2;
pub(crate) const STWO_KEY_MONTH: u8 = 3;
pub(crate) const STWO_KEY_SHIFTED_MONTH: u8 = 4;
pub(crate) const STWO_KEY_ATTR: u8 = 5;
pub(crate) const STWO_KEY_DIM: u8 = 6;
pub(crate) const STWO_KEY_JEXPR: u8 = 7;
pub(crate) const STWO_KEY_DERIVE: u8 = 8;
pub(crate) const STWO_KEY_CONST: u8 = 9;
pub(crate) const STWO_KEY_SPINE: u8 = 10;

/* ---- PostgreSQL OID / enum constants ---- */

pub(crate) use crate::agg::plan::consts::DEFAULT_COLLATION_OID;
pub(crate) const BOOLEAN_EQUAL_OPERATOR: u32 = 91;
pub(crate) const TEXT_BTREE_FAM_OID: u32 = 1994;
pub(crate) const BOOL_BTREE_FAM_OID: u32 = 424;
pub(crate) use crate::agg::plan::consts::INTEGER_BTREE_FAM_OID;
pub(crate) const OID_ARRAY_OVERLAP_OP: u32 = 2750;
pub(crate) const OID_ARRAY_CONTAINS_OP: u32 = 2751;
pub(crate) const OID_ARRAY_CONTAINED_OP: u32 = 2752;

pub(crate) use crate::abi::consts::F_TEXTEQ;
pub(crate) const F_DATE_LT: u32 = 1087;
pub(crate) const F_DATE_LE: u32 = 1088;
pub(crate) const F_DATE_GT: u32 = 1089;
pub(crate) const F_DATE_GE: u32 = 1090;
pub(crate) use crate::abi::consts::F_DATE_TIMESTAMP;
pub(crate) use crate::abi::consts::F_DATE_TIMESTAMPTZ;
pub(crate) use crate::abi::consts::F_DATE_TRUNC_TEXT_TIMESTAMP;
pub(crate) use crate::abi::consts::F_DATE_TRUNC_TEXT_TIMESTAMPTZ;
pub(crate) use crate::abi::consts::F_TIMESTAMP_DATE;
pub(crate) use crate::abi::consts::F_TIMESTAMPTZ_DATE;
pub(crate) use crate::agg::plan::consts::F_COUNT_ANY;
pub(crate) use crate::agg::plan::consts::F_DATE_MII;
pub(crate) use crate::agg::plan::consts::F_DATE_PART_TEXT_DATE;
pub(crate) use crate::agg::plan::consts::F_DATE_PART_TEXT_TIMESTAMP;
pub(crate) use crate::agg::plan::consts::F_DATE_PART_TEXT_TIMESTAMPTZ;
pub(crate) use crate::agg::plan::consts::F_DATE_PL_INTERVAL;
pub(crate) use crate::agg::plan::consts::F_DATE_PLI;
pub(crate) use crate::agg::plan::consts::F_FLOAT8_JSONB;
pub(crate) use crate::agg::plan::consts::F_INTEGER_PL_DATE;
pub(crate) use crate::agg::plan::consts::F_INTERVAL_PL_DATE;
pub(crate) use crate::agg::plan::consts::F_UNNEST_ANYARRAY;
pub(crate) const F_JSONB_EACH: u32 = 3208;
pub(crate) use crate::agg::plan::consts::F_JSONB_OBJECT_FIELD_TEXT;
pub(crate) use crate::agg::plan::consts::F_JSONB_TYPEOF;
pub(crate) const F_JSONB_ARRAY_ELEMENTS: u32 = 3219;
pub(crate) use crate::abi::consts::F_JSONB_BUILD_OBJECT_ANY;
pub(crate) use crate::agg::plan::consts::F_NUMERIC_JSONB;
pub(crate) const F_JSONB_ARRAY_ELEMENTS_TEXT: u32 = 3465;
pub(crate) use crate::agg::plan::consts::F_JSONB_OBJECT_FIELD;
pub(crate) const F_JSONB_TO_RECORDSET: u32 = 3491;
pub(crate) const F_JSONB_OBJECT_KEYS: u32 = 3931;
pub(crate) const F_JSONB_EACH_TEXT: u32 = 3932;
pub(crate) use crate::agg::plan::consts::F_JSONB_EXTRACT_PATH_TEXT;
pub(crate) use crate::agg::plan::consts::F_JSONB_PATH_EXISTS;
pub(crate) use crate::agg::plan::consts::F_JSONB_PATH_EXISTS_OPR;
pub(crate) const F_JSONB_NE: u32 = 4038;
pub(crate) use crate::agg::plan::consts::F_EXTRACT_TEXT_DATE;
pub(crate) use crate::agg::plan::consts::F_EXTRACT_TEXT_TIMESTAMP;
pub(crate) use crate::agg::plan::consts::F_EXTRACT_TEXT_TIMESTAMPTZ;
pub(crate) use crate::agg::plan::consts::F_JSONB_CONTAINED;
pub(crate) use crate::agg::plan::consts::F_JSONB_CONTAINS;
pub(crate) use crate::agg::plan::consts::F_JSONB_EQ;
pub(crate) use crate::agg::plan::consts::F_JSONB_EXISTS;
pub(crate) use crate::agg::plan::consts::F_JSONB_EXISTS_ALL;
pub(crate) use crate::agg::plan::consts::F_JSONB_EXISTS_ANY;

pub(crate) const INNER_VAR: i32 = -1;
pub(crate) const OUTER_VAR: i32 = -2;
pub(crate) const INDEX_VAR: i32 = -3;

pub(crate) use crate::agg::plan::consts::PVC_INCLUDE_AGGREGATES;
pub(crate) const PVC_RECURSE_AGGREGATES: i32 = 2;
pub(crate) const PVC_RECURSE_WINDOWFUNCS: i32 = 8;
pub(crate) const PVC_RECURSE_PLACEHOLDERS: i32 = 32;
pub(crate) use crate::agg::plan::consts::QTW_EXAMINE_RTES_BEFORE;
pub(crate) const MCXT_ALLOC_ZERO: i32 = 0x04;

pub(crate) const JOIN_INNER: i32 = 0;
pub(crate) const JOIN_LEFT: i32 = 1;
pub(crate) const JOIN_SEMI: i32 = 4;

pub(crate) const RTE_RELATION: i32 = 0;
pub(crate) const RTE_SUBQUERY: i32 = 1;
pub(crate) const RTE_FUNCTION: i32 = 3;
pub(crate) const RTE_CTE: i32 = 6;

pub(crate) const RELOPT_BASEREL: i32 = 0;
pub(crate) const RELOPT_JOINREL: i32 = 1;

pub(crate) const RELKIND_RELATION: i32 = b'r' as i32;
pub(crate) const RELKIND_PARTITIONED_TABLE: i32 = b'p' as i32;
pub(crate) const RELKIND_MATVIEW: i32 = b'm' as i32;

pub(crate) const CMD_SELECT: i32 = 1;
pub(crate) const PARAM_EXTERN: i32 = 0;
pub(crate) const PARAM_EXEC: i32 = 1;
pub(crate) const PARAM_SUBLINK: i32 = 2;

pub(crate) const AND_EXPR: i32 = 0;
pub(crate) const OR_EXPR: i32 = 1;
pub(crate) const NOT_EXPR: i32 = 2;

pub(crate) const IS_NULL: i32 = 0;
pub(crate) const IS_NOT_NULL: i32 = 1;

pub(crate) const IS_TRUE: i32 = 0;
pub(crate) const IS_FALSE: i32 = 2;
pub(crate) const IS_NOT_UNKNOWN: i32 = 5;

pub(crate) const EXISTS_SUBLINK: i32 = 0;
pub(crate) const ANY_SUBLINK: i32 = 2;
pub(crate) const ARRAY_SUBLINK: i32 = 6;

pub(crate) const COERCE_IMPLICIT_CAST: i32 = 2;
pub(crate) const PROVOLATILE_VOLATILE: i32 = b'v' as i32;
pub(crate) const LIMIT_OPTION_COUNT: i32 = 0;
pub(crate) const JSONPATH_LAX: u32 = 0x8000_0000;

pub(crate) const JBV_NULL: i32 = 0;
pub(crate) const JBV_STRING: i32 = 1;
pub(crate) const JBV_NUMERIC: i32 = 2;
pub(crate) const JBV_BOOL: i32 = 3;
pub(crate) const JBV_BINARY: i32 = 18;

pub(crate) const WJB_KEY: i32 = 1;
pub(crate) const WJB_VALUE: i32 = 2;
pub(crate) const WJB_ELEM: i32 = 3;
pub(crate) const WJB_BEGIN_OBJECT: i32 = 6;
pub(crate) const WJB_END_OBJECT: i32 = 7;

/* Normalized JsonPathItemType from un_exec_json_jp */
pub(crate) const UN_JPI_ROOT: i32 = 1;
pub(crate) const UN_JPI_KEY: i32 = 2;
pub(crate) const UN_JPI_ANY_ARRAY: i32 = 3;
pub(crate) const UN_JPI_FILTER: i32 = 4;
pub(crate) const UN_JPI_NOT: i32 = 5;
pub(crate) const UN_JPI_AND: i32 = 6;
pub(crate) const UN_JPI_OR: i32 = 7;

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

/// C-ABI mirror of `SiftAggPgIn` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggPgIn {
    pub typid: u32,
    pub scale: c_int,
}

/// C-ABI mirror of `SiftAggPgItem` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggPgItem {
    pub expr: *mut c_void,
    pub restype: u32,
    pub nin: c_int,
    pub col: [CSiftAggCol; SIFT_AGG_MAX_COLS],
}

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

pub(crate) use crate::abi::sift_types::CSiftAggKey;

/// C-ABI mirror of `SiftAggInCol` (`src/agg/batch_source.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggInCol {
    pub attno: i16,
    pub typid: u32,
    pub r#type: u32,
    pub scale: i16,
    pub prec: u8,
    pub path: *const c_void,
    pub numeric_match: *const c_void,
    pub jsonb_cast: bool,
    pub jint: bool,
}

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

pub(crate) use crate::agg::plan::abi::join::CSiftAggExistsTestDim;

/// Inline helpers matching C headers (`agg/vclass.h`, `agg/ext.h`, `agg/engine.h`).
#[inline]
pub(crate) fn vatt_is_json(attno: c_int) -> bool {
    attno >= SIFT_AGG_JVIRT_VATT && attno < SIFT_AGG_JVIRT_VATT + 6 * SIFT_AGG_JVIRT_SPAN
}

#[inline]
pub(crate) fn vatt_is_presence(attno: c_int) -> bool {
    attno >= SIFT_AGG_JPRES_VATT && attno < SIFT_AGG_JPRES_VATT + SIFT_AGG_JVIRT_SPAN
}

#[inline]
pub(crate) fn vatt_is_held(attno: c_int) -> bool {
    attno >= SIFT_AGG_JHELD_VATT && attno < SIFT_AGG_JHELD_VATT + SIFT_AGG_JVIRT_SPAN
}

#[inline]
pub(crate) fn vatt_col(attno: c_int, orig_attno: c_int, typid: u32, scale: c_int) -> CSiftAggCol {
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
pub(crate) fn col_is_flag(c: &CSiftAggCol) -> bool {
    c.src == SAGG_SRC_ATTR
        && c.derive == 0
        && c.jleaf == 0
        && c.attno >= SIFT_AGG_XFLAG_VATT
        && c.attno < SIFT_AGG_XFLAG_VATT + SIFT_AGG_XTESTS as c_int
}

#[inline]
pub(crate) fn elem_ord_slot(e: &CSiftAggXElem) -> c_int {
    let n = (e.ncols as usize).min(SIFT_AGG_XELEM_COLS);
    for c in 0..n {
        if e.col_leaf[c] == SIFT_AGG_ORD_LEAF {
            return c as c_int;
        }
    }
    -1
}

#[inline]
pub(crate) fn ext_stream(x: &CSiftAggExt, s: c_int) -> &CSiftAggXElem {
    if s == 0 {
        &x.elem
    } else {
        &x.streams[(s - 1) as usize]
    }
}

#[inline]
pub(crate) fn ext_stream_mut(x: &mut CSiftAggExt, s: c_int) -> &mut CSiftAggXElem {
    if s == 0 {
        &mut x.elem
    } else {
        &mut x.streams[(s - 1) as usize]
    }
}

#[inline]
pub(crate) fn xdim_key_is_col(d: &CSiftAggXDim, k: usize) -> bool {
    d.kx[k] == 0
}

#[inline]
pub(crate) fn spec_fvec(spec: &CSiftAggSpec) -> c_int {
    let mut n = 2 * spec.naggs;
    let naggs = spec.naggs.max(0) as usize;
    for j in 0..naggs {
        // SAFETY: caller provides valid `spec.agg` for `naggs`.
        n += unsafe { (*spec.agg.add(j)).nxcols };
    }
    n
}

#[inline]
pub(crate) fn spec_nvec(spec: &CSiftAggSpec) -> c_int {
    spec_fvec(spec) + spec.nfcols
}

#[inline]
pub(crate) fn key_bin_idx(spec: &CSiftAggSpec, key_idx: c_int) -> Option<usize> {
    let nb = (spec.nbins.max(0) as usize).min(SIFT_AGG_MAX_KEYS);
    (0..nb).find(|&b| spec.bin[b].key == key_idx)
}

#[inline]
pub(crate) fn kind_distinct(kind: u32) -> bool {
    kind == sift_abi::agg::SAGG_COUNT_DISTINCT
        || kind == sift_abi::agg::SAGG_SUM_DISTINCT
        || kind == sift_abi::agg::SAGG_AVG_DISTINCT
}

#[inline]
pub(crate) fn distinct_fusable(a: &CSiftAggCall) -> bool {
    a.kind == sift_abi::agg::SAGG_COUNT_DISTINCT && a.fclause > 0 && a.nxcols == 0
}

#[inline]
pub(crate) fn col_class(c: &CSiftAggCol) -> u32 {
    if c.scale > 0 {
        return sift_abi::agg::SAGG_C_I64;
    }
    if c.scale == SIFT_AGG_SCALE_DATUM {
        return sift_abi::agg::SAGG_C_DATUM;
    }
    crate::agg1_exec_ffi::agg_class_of_oid(c.typid)
}

#[inline]
pub(crate) fn unnest_class(typid: u32) -> u32 {
    if typid == sift_abi::pg::BPCHAROID {
        sift_abi::agg::SAGG_C_TEXT
    } else if typid == sift_abi::pg::NUMERICOID {
        sift_abi::agg::SAGG_C_I64
    } else {
        crate::agg1_exec_ffi::agg_class_of_oid(typid)
    }
}

impl CSiftAggCol {
    #[inline]
    pub(crate) const fn zeroed() -> Self {
        Self {
            attno: 0,
            typid: 0,
            collid: 0,
            scale: 0,
            jleaf: 0,
            jmember: 0,
            jtype: false,
            jsonb_cast: false,
            jint: false,
            src: 0,
            dim: 0,
            slot: 0,
            derive: 0,
        }
    }
}

impl CSiftAggXElem {
    #[inline]
    pub(crate) const fn zeroed() -> Self {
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

impl CSiftAggElemRte {
    #[inline]
    pub(crate) const fn zeroed() -> Self {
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

impl CSiftAggPipeGate {
    #[inline]
    pub(crate) const fn zeroed() -> Self {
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

impl CSiftAggXTest {
    #[inline]
    pub(crate) const fn zeroed() -> Self {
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

#[inline]
pub(crate) fn sift_vec_zero() -> CSiftVec {
    // SAFETY: `CSiftVec` is pure POD pointers/integers/booleans.
    let mut v: CSiftVec = unsafe { core::mem::zeroed() };
    v.dense = true;
    v
}

#[inline]
pub(crate) fn sift_vec_dense(data: *mut c_void, valid: *mut u64, len: u16, ty: u32) -> CSiftVec {
    let mut v = sift_vec_zero();
    v.data = data;
    v.valid = valid;
    v.len = len;
    v.r#type = ty;
    v
}

#[inline]
pub(crate) fn pgexpr_item_zero() -> CSiftAggPgItem {
    CSiftAggPgItem {
        expr: core::ptr::null_mut(),
        restype: 0,
        nin: 0,
        col: [CSiftAggCol::zeroed(); SIFT_AGG_MAX_COLS],
    }
}

#[inline]
pub(crate) fn batch_sel_zero(n_raw: u16) -> CSiftBatchSel {
    // SAFETY: `CSiftBatchSel` is pure POD integers/booleans.
    let mut bs: CSiftBatchSel = unsafe { core::mem::zeroed() };
    bs.n_raw = n_raw;
    bs
}

#[inline]
pub(crate) fn f6_op_req_zero() -> crate::agg::plan::common::SiftRsF6OpReq {
    // SAFETY: `SiftRsF6OpReq` is pure POD scalars/pointers.
    unsafe { core::mem::zeroed() }
}
