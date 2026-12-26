//! Shared C-ABI constants for `agg::plan`.

#![cfg_attr(not(feature = "host-pg"), allow(dead_code))]

#[allow(unused_imports)]
pub use crate::abi::consts::AGG_REFUSE_COST;
#[allow(unused_imports)]
pub use crate::abi::consts::AGG_REFUSE_DETACHED;
#[allow(unused_imports)]
pub use crate::abi::consts::AGGKIND_NORMAL;
pub use sift_pg_agg_abi::plan_consts::SIFT_FUSE_MAX_SPANS;
pub const AGG_REFUSE_JOIN: u32 = 12;
pub const AGG_REFUSE_KEY: u32 = 5;
#[allow(unused_imports)]
pub use crate::abi::consts::AGG_REFUSE_NONE;
pub use sift_pg_base::abi::engine::plan::AGG_REFUSE_NO_SOURCE;
pub const AGG_REFUSE_OTHER: u32 = 1;
#[allow(unused_imports)]
pub use crate::abi::consts::AGG_REFUSE_PREDICATE;
pub const AGG_REFUSE_SCOPE: u32 = 9;
pub const AGG_REFUSE_WHERE: u32 = 3;
pub const AND_EXPR: u64 = 0;
#[allow(unused_imports)]
pub use crate::abi::consts::BMS_SINGLETON;
pub const BOOL_IS_TRUE: u64 = 0;
#[allow(unused_imports)]
pub use crate::abi::consts::BTREE_AM_OID;
pub const BT_EQUAL_STRAT: u64 = 3;
pub use sift_pg_base::abi::engine::plan::CMD_SELECT;
pub const CMD_UTILITY: u64 = 6;
pub const CTE_MAX_COPIES: i32 = 32;
pub const CTE_MAX_NESTED_COPIES: i32 = 8;
pub const F_DATE_PART_TEXT_DATE: u32 = 1384;
pub const F_DATE_PART_TEXT_TIMESTAMP: u32 = 2021;
pub const F_DATE_PART_TEXT_TIMESTAMPTZ: u32 = 1171;
#[allow(unused_imports)]
pub use crate::abi::consts::F_DATE_TIMESTAMP;
#[allow(unused_imports)]
pub use crate::abi::consts::F_DATE_TIMESTAMPTZ;
#[allow(unused_imports)]
pub use crate::abi::consts::F_DATE_TRUNC_TEXT_TIMESTAMP;
#[allow(unused_imports)]
pub use crate::abi::consts::F_DATE_TRUNC_TEXT_TIMESTAMPTZ;
pub const F_DATE_TRUNC_TEXT_TIMESTAMPTZ_TEXT: u32 = 1284;
pub const F_EQSEL: u64 = 101;
pub const F_EXTRACT_TEXT_DATE: u32 = 6199;
pub const F_EXTRACT_TEXT_TIMESTAMP: u32 = 6202;
pub const F_EXTRACT_TEXT_TIMESTAMPTZ: u32 = 6203;
pub const F_FLOAT8MUL: u64 = 216;
pub const F_FLOAT8_FLOAT4: u64 = 311;
pub const F_FLOAT8_INT2: u64 = 235;
pub const F_FLOAT8_INT4: u64 = 316;
pub const F_FLOAT8_INT8: u64 = 482;
pub const F_INT2EQ: u64 = 63;
pub const F_INT4EQ: u64 = 65;
pub const F_INT4_INT2: u64 = 313;
pub const F_INT8EQ: u64 = 467;
pub const F_INT8_INT2: u64 = 754;
pub const F_INT8_INT4: u64 = 481;
pub const F_JSONB_ARRAY_ELEMENTS: u64 = 3219;
pub const F_JSONB_ARRAY_ELEMENTS_TEXT: u64 = 3465;
#[allow(unused_imports)]
pub use crate::abi::consts::F_JSONB_ARRAY_LENGTH;
pub const F_JSONB_EACH: u64 = 3208;
pub const F_JSONB_EACH_TEXT: u64 = 3932;
pub const F_JSONB_EXISTS: u32 = 4047;
pub const F_JSONB_OBJECT_FIELD: u32 = 3478;
pub const F_JSONB_OBJECT_FIELD_TEXT: u32 = 3214;
pub const F_JSONB_TO_RECORDSET: u64 = 3491;
pub const F_NUMERIC_INT2: u64 = 1782;
pub const F_NUMERIC_INT4: u64 = 1740;
pub const F_NUMERIC_INT8: u64 = 1781;
pub const F_SUM_FLOAT4: u64 = 2110;
pub const F_SUM_FLOAT8: u64 = 2111;
#[allow(unused_imports)]
pub use crate::abi::consts::F_TEXTEQ;
#[allow(unused_imports)]
pub use crate::abi::consts::F_TIMESTAMP_DATE;
pub const INNER_VAR: u32 = (-1i32) as u32;
pub const INTEGER_BTREE_FAM_OID: u32 = 1976;
pub use sift_pg_base::abi::engine::plan::IS_NULL;
pub const IS_NULL_TEST: u64 = 0;
#[allow(unused_imports)]
pub use crate::abi::consts::JOIN_LEFT;
#[allow(unused_imports)]
pub use crate::abi::consts::JOIN_SEMI;
pub use sift_pg_base::abi::engine::plan::JOIN_INNER;
pub use sift_pg_base::abi::engine::plan::LIMIT_OPTION_COUNT;
pub const LIMIT_OPTION_WITH_TIES: u64 = 1;
pub const MAX_ALLOC_SIZE: u64 = 0x3fff_ffff;
pub const OR_EXPR: u64 = 1;
pub use sift_pg_agg_exec::shared::plan_consts::OUTER_VAR;
pub const PARAM_EXEC: u64 = 1;
pub const PARAM_EXTERN: u64 = 0;
pub const PG_CATALOG_NAMESPACE: u32 = 11;
pub const PG_COST_FUZZ: f64 = 1.01;
pub const QFEAT_EX_DIST_AGG: u8 = 1 << 1;
pub const QFEAT_EX_HAS_AGGS: u8 = 1 << 3;
pub const QFEAT_EX_HAVING_AGGS: u8 = 1 << 0;
pub const QFEAT_EX_MULTI_REL: u8 = 1 << 2;
pub const QTW_EXAMINE_RTES_BEFORE: i32 = 1 << 4;
pub const RELKIND_FOREIGN_TABLE: u64 = b'f' as u64;
#[allow(unused_imports)]
pub use crate::abi::consts::RELKIND_PARTITIONED_TABLE;
pub const RELKIND_VIEW: u64 = b'v' as u64;
#[allow(unused_imports)]
pub use crate::abi::consts::RELOPT_BASEREL;
#[allow(unused_imports)]
pub use crate::abi::consts::RTE_CTE;
#[allow(unused_imports)]
pub use crate::abi::consts::RTE_FUNCTION;
pub use sift_pg_base::abi::engine::plan::RELOPT_JOINREL;
pub use sift_pg_base::abi::engine::plan::RELOPT_OTHER_MEMBER_REL;
pub const RTE_RELATION: u64 = 0;
pub const RTE_SUBQUERY: u64 = 1;
#[allow(unused_imports)]
pub use crate::abi::consts::RTE_VALUES;
pub const SAGG_J_FULL_EQUI: u32 = 7;
pub const SAGG_J_RANGE_RIGHT: u32 = 10;
pub const SAGG_J_RIGHT_ANTI: u32 = 11;
pub const SAGG_J_RIGHT_EQUI: u32 = 6;
pub const SCP_EQ: i32 = 4;
pub const SCP_IN: i32 = 5;
pub const SCP_RANGE: i32 = 6;
pub const SELF_ITEM_POINTER_ATTNO: i16 = -1;
pub const SIFT_AGG_CARD_TRUST: f64 = 0.5;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_AGG_JVIRT_SPAN;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_AGG_JVIRT_VATT;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_AGG_MAX_COLS;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_CSTAT_HAS_MSTATS;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_CSTAT_HAS_NDV;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_CSTAT_HAS_RANGE;

pub const SIFT_HYB_ARRAY_GUESS: f64 = 10.0;
pub const SIFT_OPEN_OPS: f64 = 40000.0;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_STAR_MAX_DIMS;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_STAR_MAX_KEYS;
pub const SIFT_SUBSELECT_RUN_OPS: f64 = 60.0;
pub const SIFT_TIDB_POINT_MAX: f64 = 256.0;
pub use sift_pg_agg_exec::shared::plan_consts::TAG_BOOLEXPR;
pub const TAG_BOOLTEST: u64 = 8;
pub use sift_pg_agg_exec::shared::plan_consts::TAG_CONST;
pub use sift_pg_agg_exec::shared::plan_consts::TAG_FUNCEXPR;
pub use sift_pg_agg_exec::shared::plan_consts::TAG_NULLTEST;
pub use sift_pg_agg_exec::shared::plan_consts::TAG_OPEXPR;
pub const TAG_SAOP: u64 = 9;
pub const TAG_SUBLINK: u64 = 14;
#[allow(unused_imports)]
pub use crate::abi::consts::END_TIMESTAMP;
#[allow(unused_imports)]
pub use crate::abi::consts::FIRST_LOW_INVALID_HEAP_ATT;
#[allow(unused_imports)]
pub use crate::abi::consts::TEXTARRAYOID;
pub const F_JSONB_TYPEOF: u32 = 3210;
#[allow(unused_imports)]
pub use crate::abi::consts::SAGG_J_INNER_EQUI;
#[allow(unused_imports)]
pub use crate::abi::consts::SAGG_J_LEFT_EQUI;
#[allow(unused_imports)]
pub use crate::abi::consts::SAGG_J_SEMI_EQUI;
#[allow(unused_imports)]
pub use crate::abi::consts::SAGG_SRC_ATTR;
#[allow(unused_imports)]
pub use crate::abi::consts::SAGG_SRC_DIM;
#[allow(unused_imports)]
pub use crate::abi::consts::SAGG_SRC_ELEM;
#[allow(unused_imports)]
pub use crate::abi::consts::SEEK_SET;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_AGG_BQ_RELID;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_AGG_SCORE_ATTNO;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_CLAUSE_MAX_PREDS;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_KEY_COLS_MAX;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_VEC_ALIGN;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_VEC_PAD;
#[allow(unused_imports)]
pub use crate::abi::consts::SSC_STR;
#[allow(unused_imports)]
pub use crate::abi::consts::SSP_EXACT;
#[allow(unused_imports)]
pub use crate::abi::consts::SVD_PG_EXPR;
#[allow(unused_imports)]
pub use crate::abi::consts::UUID_LEN;
pub use sift_pg_agg_exec::shared::plan_consts::PVC_RECURSE_PLACEHOLDERS;
pub use sift_pg_agg_exec::shared::plan_consts::SDB_OK;
pub use sift_pg_agg_exec::shared::plan_consts::SSC_INT;
pub use sift_pg_agg_exec::shared::plan_consts::TAG_AGGREF;
pub use sift_pg_agg_exec::shared::plan_consts::TAG_PARAM;
pub use sift_pg_agg_exec::shared::plan_consts::TAG_PHV;
pub use sift_pg_agg_exec::shared::plan_consts::TAG_VAR;
pub use sift_pg_agg_exec::shared::plan_consts::TAG_WINDOWFUNC;
pub const DEFAULT_COLLATION_OID: u32 = 100;
pub const F_COUNT_ANY: u32 = 2147;
pub const F_DATE_MII: u32 = 1142;
pub const F_DATE_PLI: u32 = 1141;
pub const F_DATE_PL_INTERVAL: u32 = 2071;
pub const F_ELEM_CONTAINED_BY_RANGE: u32 = 3860;
pub const F_FLOAT4_JSONB: u32 = 3453;
pub const F_FLOAT8_JSONB: u32 = 2580;
pub const F_INT2_JSONB: u32 = 3450;
pub const F_INT4_JSONB: u32 = 3451;
pub const F_INT8_JSONB: u32 = 3452;
pub const F_INTEGER_PL_DATE: u32 = 2550;
pub const F_INTERVAL_PL_DATE: u32 = 2546;
pub const F_INTERVAL_PL_TIMESTAMPTZ: u32 = 2549;
pub const F_JSONB_CONTAINED: u32 = 4050;
pub const F_JSONB_CONTAINS: u32 = 4046;
pub const F_JSONB_EQ: u32 = 4043;
pub const F_JSONB_EXISTS_ALL: u32 = 4049;
pub const F_JSONB_EXISTS_ANY: u32 = 4048;
pub const F_JSONB_EXTRACT_PATH_TEXT: u32 = 3940;
pub const F_JSONB_PATH_EXISTS: u32 = 4005;
pub const F_JSONB_PATH_EXISTS_OPR: u32 = 4010;
pub const F_NUMERIC_JSONB: u32 = 3449;
pub const F_TIMESTAMPTZ_MI_INTERVAL: u32 = 1190;
pub const F_TIMESTAMPTZ_PL_INTERVAL: u32 = 1189;
pub const F_UNNEST_ANYARRAY: u32 = 2331;
pub const INDEX_VAR: u32 = (-3i32) as u32;
pub const MONTH_CACHE_LEN: usize = 1 << 12;
pub const OID_BOOL: u32 = 16;
pub const OID_DATE: u32 = 1082;
pub const OID_DATERANGE: u32 = 3912;
pub const OID_FLOAT8: u32 = 701;
pub const OID_INT2: u32 = 21;
pub const OID_INT4: u32 = 23;
pub const OID_INT8: u32 = 20;
pub const OID_JSONB: u32 = 3802;
pub const OID_TEXT: u32 = 25;
pub const OID_TIMESTAMP: u32 = 1114;
pub const OID_TSRANGE: u32 = 3908;
pub const OID_TSTZRANGE: u32 = 3910;
pub const OID_VARCHAR: u32 = 1043;
#[allow(unused_imports)]
pub use crate::abi::consts::PVC_INCLUDE_AGGREGATES;
pub const SAGG_EMPTY_ALL: u32 = 2;
pub const SAGG_EMPTY_FIRST: u32 = 1;
pub const SAGG_E_EACH: u32 = 7;
pub const SAGG_E_EACH_TEXT: u32 = 8;
pub const SAGG_E_OBJECT_KEYS: u32 = 4;
pub const SAGG_E_UNNEST: u32 = 0;
pub const SAGG_OUT_KEY: u32 = 1;
pub const SCOPE_TOPK_MAX_KEYS: i32 = 64;
pub const SIFT_AGG_JOINED_DIM: i32 = 16;
pub const SIFT_AGG_PGX_INTS: i64 = 5;
pub use sift_pg_agg_exec::shared::plan_consts::SIFT_AGG_PGX_RELID;
pub const SIFT_AGG_REFUSE_JSON_ORDER: u32 = 12;
pub const SIFT_GATHER_NONE: u32 = 4294967295;
pub const SIFT_LIKE_OTHER: u32 = 0;
pub const SKEY_BYTES: usize = 72;
pub const SPO_EQ: u32 = 0;
pub const SSO_EMPTY: u64 = 1;
pub const SSO_SCAN: u64 = 2;
pub const SVD_ARITH: u32 = 5;
pub use sift_pg_agg_exec::shared::plan_consts::SVD_NUM_EXPR;
pub const SVX_CONST: u32 = 1;
pub const SVX_NULL: u32 = 2;
pub const TAG_LIST: u64 = 38;
pub const VOP_FLAG_NEGATE: u16 = 64;
