//! Shared C-ABI constants for `agg::plan`.

pub use crate::abi::consts::{
    AGG_REFUSE_COST, AGG_REFUSE_DETACHED, AGG_REFUSE_NONE, AGG_REFUSE_PREDICATE, AGGKIND_NORMAL,
    BMS_SINGLETON, BTREE_AM_OID, END_TIMESTAMP, F_DATE_TIMESTAMP, F_DATE_TIMESTAMPTZ,
    F_DATE_TRUNC_TEXT_TIMESTAMP, F_DATE_TRUNC_TEXT_TIMESTAMPTZ, F_JSONB_ARRAY_LENGTH, F_TEXTEQ,
    F_TIMESTAMP_DATE, FIRST_LOW_INVALID_HEAP_ATT, JOIN_LEFT, JOIN_SEMI, PVC_INCLUDE_AGGREGATES,
    RELKIND_PARTITIONED_TABLE, RELOPT_BASEREL, RTE_CTE, RTE_FUNCTION, RTE_VALUES,
    SAGG_J_INNER_EQUI, SAGG_J_LEFT_EQUI, SAGG_J_SEMI_EQUI, SAGG_SRC_ATTR, SAGG_SRC_DIM,
    SAGG_SRC_ELEM, SEEK_SET, SIFT_AGG_BQ_RELID, SIFT_AGG_JVIRT_SPAN, SIFT_AGG_JVIRT_VATT,
    SIFT_AGG_JVIRT_VATT as SIFT_AGG_JTYPE_VATT, SIFT_AGG_MAX_COLS, SIFT_AGG_SCORE_ATTNO,
    SIFT_CLAUSE_MAX_PREDS, SIFT_CSTAT_HAS_MSTATS, SIFT_CSTAT_HAS_NDV, SIFT_CSTAT_HAS_RANGE,
    SIFT_KEY_COLS_MAX, SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS, SIFT_VEC_ALIGN, SIFT_VEC_PAD,
    SSC_STR, SSP_EXACT, SVD_PG_EXPR, TEXTARRAYOID, UUID_LEN,
};
pub use sift_agg_vexpr::ast::F_COUNT_ANY;
pub use sift_cost::hybrid_cost::SIFT_TIDB_POINT_MAX;
pub use sift_pg_agg_abi::consts::SIFT_FUSE_MAX_SPANS;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::abi::par::SAGG_OUT_KEY;
pub use sift_pg_agg_exec::consts::{PG_CATALOG_NAMESPACE, SVX_CONST, SVX_NULL};
pub use sift_pg_agg_exec::shared::plan::consts::OUTER_VAR;
pub use sift_pg_agg_exec::shared::plan::consts::PVC_RECURSE_PLACEHOLDERS;
pub use sift_pg_agg_exec::shared::plan::consts::SDB_OK;
pub use sift_pg_agg_exec::shared::plan::consts::SIFT_AGG_PGX_RELID;
pub use sift_pg_agg_exec::shared::plan::consts::SSC_INT;
pub use sift_pg_agg_exec::shared::plan::consts::SVD_NUM_EXPR;
pub use sift_pg_agg_exec::shared::plan::consts::TAG_AGGREF;
pub use sift_pg_agg_exec::shared::plan::consts::TAG_BOOLEXPR;
pub use sift_pg_agg_exec::shared::plan::consts::TAG_CONST;
pub use sift_pg_agg_exec::shared::plan::consts::TAG_FUNCEXPR;
pub use sift_pg_agg_exec::shared::plan::consts::TAG_NULLTEST;
pub use sift_pg_agg_exec::shared::plan::consts::TAG_OPEXPR;
pub use sift_pg_agg_exec::shared::plan::consts::TAG_PARAM;
pub use sift_pg_agg_exec::shared::plan::consts::TAG_PHV;
pub use sift_pg_agg_exec::shared::plan::consts::TAG_VAR;
pub use sift_pg_agg_exec::shared::plan::consts::TAG_WINDOWFUNC;
pub use sift_pg_base::abi::engine::plan::{
    AGG_REFUSE_NO_SOURCE, CMD_SELECT, IS_NULL, JOIN_INNER, LIMIT_OPTION_COUNT, RELOPT_JOINREL,
    RELOPT_OTHER_MEMBER_REL,
};
pub use sift_pg_f2_storage::consts::{SIFT_AGG_JOINED_DIM, SPO_EQ};
pub use sift_planner::fusion_safety::SAGG_E_EACH;
pub const ACCESS_SHARE_LOCK_LONG: i64 = crate::abi::consts::ACCESS_SHARE_LOCK as i64;
pub const AGG_CMP_NE: i32 = 6;
pub const AGG_CMP_NE_LONG: i64 = AGG_CMP_NE as i64;
pub const AGG_REFUSE_JOIN: u32 = 12;
pub use sift_pg_base::abi::consts::AGG_REFUSE_KEY;
pub const AGG_REFUSE_OTHER: u32 = 1;
pub const AGG_REFUSE_SCOPE: u32 = 9;
pub const AGG_REFUSE_WHERE: u32 = 3;
pub const AGG_REFUSE_WHERE_WORD: u64 = AGG_REFUSE_WHERE as u64;
pub const AND_EXPR: u64 = 0;
pub const AND_EXPR_INT: i32 = AND_EXPR as i32;
pub const ANY_SUBLINK: i32 = 2;
pub const ANY_SUBLINK_ID: u32 = ANY_SUBLINK as u32;
pub const ANY_SUBLINK_WORD: u64 = ANY_SUBLINK as u64;
pub const ARRAY_SUBLINK_INT: i32 = crate::abi::consts::ARRAY_SUBLINK as i32;
pub const BOOL_BTREE_FAM_OID: u32 = 424;
pub const BOOL_BTREE_FAM_OID_WORD: u64 = BOOL_BTREE_FAM_OID as u64;
pub const BOOL_IS_TRUE: u64 = 0;
pub const BOOL_IS_TRUE_ID: u32 = BOOL_IS_TRUE as u32;
pub const BT_EQUAL_STRAT: u64 = sift_scope_plan::window::BT_EQUAL as u64;
pub const BT_EQUAL_STRAT_INT: i32 = BT_EQUAL_STRAT as i32;
pub const CMD_SELECT_INT: i32 = crate::abi::engine::plan::CMD_SELECT as i32;
pub const CMD_UTILITY: u64 = 6;
pub const CTE_MAX_COPIES: i32 = 32;
pub const CTE_MAX_NESTED_COPIES: i32 = 8;
pub const C_COLLATION_OID_WORD: u64 = crate::abi::consts_shared::C_COLLATION_OID as u64;
pub const DATEVAL_NOBEGIN_LONG: i64 = crate::abi::consts_shared::DATEVAL_NOBEGIN as i64;
pub const DEFAULT_COLLATION_OID: u32 = 100;
pub const DEFAULT_COLLATION_OID_WORD: u64 = DEFAULT_COLLATION_OID as u64;
pub const EXISTS_SUBLINK: i32 = 0;
pub const EXISTS_SUBLINK_ID: u32 = EXISTS_SUBLINK as u32;
pub const EXISTS_SUBLINK_WORD: u64 = EXISTS_SUBLINK as u64;
pub const EXPR_SUBLINK: u32 = 4;
pub const EXPR_SUBLINK_WORD: u64 = EXPR_SUBLINK as u64;
pub const FIRST_NORMAL_OBJECT_ID: u32 = 16384;
pub const FORWARD_SCAN: u64 = 1;
pub const FORWARD_SCAN_INT: i32 = FORWARD_SCAN as i32;
pub const F_ARRAY_AGG_ANYNONARRAY: u32 = 2335;
pub const F_ARRAY_AGG_ANYNONARRAY_WORD: u64 = F_ARRAY_AGG_ANYNONARRAY as u64;
pub const F_AVG_FLOAT4: u32 = 2104;
pub const F_AVG_FLOAT4_WORD: u64 = F_AVG_FLOAT4 as u64;
pub const F_AVG_FLOAT8: u32 = 2105;
pub const F_AVG_FLOAT8_WORD: u64 = F_AVG_FLOAT8 as u64;
pub const F_DATE_MII: u32 = 1142;
pub const F_DATE_PART_TEXT_DATE: u32 = 1384;
pub const F_DATE_PART_TEXT_TIMESTAMP: u32 = 2021;
pub const F_DATE_PART_TEXT_TIMESTAMPTZ: u32 = 1171;
pub const F_DATE_PLI: u32 = 1141;
pub const F_DATE_PL_INTERVAL: u32 = 2071;
pub const F_DATE_TRUNC_TEXT_TIMESTAMPTZ_TEXT: u32 = 1284;
pub const F_ELEM_CONTAINED_BY_RANGE: u32 = 3860;
pub const F_ELEM_CONTAINED_BY_RANGE_WORD: u64 = F_ELEM_CONTAINED_BY_RANGE as u64;
pub const F_EQSEL: u64 = 101;
pub const F_EQSEL_OID: u32 = F_EQSEL as u32;
pub const F_EXTRACT_TEXT_DATE: u32 = 6199;
pub const F_EXTRACT_TEXT_TIMESTAMP: u32 = 6202;
pub const F_EXTRACT_TEXT_TIMESTAMPTZ: u32 = 6203;
pub const F_FLOAT4_JSONB: u32 = 3453;
pub const F_FLOAT8MUL: u64 = 216;
pub const F_FLOAT8_FLOAT4: u64 = 311;
pub const F_FLOAT8_FLOAT4_OID: u32 = F_FLOAT8_FLOAT4 as u32;
pub const F_FLOAT8_INT2: u64 = 235;
pub const F_FLOAT8_INT4: u64 = 316;
pub const F_FLOAT8_INT8: u64 = 482;
pub const F_FLOAT8_JSONB: u32 = 2580;
pub const F_INT2EQ_WORD: u64 = crate::abi::consts_shared::F_INT2EQ as u64;
pub const F_INT2_JSONB: u32 = 3450;
pub const F_INT4EQ_WORD: u64 = crate::abi::consts_shared::F_INT4EQ as u64;
pub const F_INT4_INT2: u64 = 313;
pub const F_INT4_INT2_OID: u32 = F_INT4_INT2 as u32;
pub const F_INT4_JSONB: u32 = 3451;
pub const F_INT8EQ_WORD: u64 = crate::abi::consts_shared::F_INT8EQ as u64;
pub const F_INT8_INT2: u64 = 754;
pub const F_INT8_INT2_OID: u32 = F_INT8_INT2 as u32;
pub const F_INT8_INT4: u64 = 481;
pub const F_INT8_INT4_OID: u32 = F_INT8_INT4 as u32;
pub const F_INT8_JSONB: u32 = 3452;
pub const F_INT8_NUMERIC: u32 = 1779;
pub const F_INTEGER_PL_DATE: u32 = 2550;
pub const F_INTERVAL_PL_DATE: u32 = 2546;
pub const F_INTERVAL_PL_TIMESTAMPTZ: u32 = 2549;
pub const F_JSONB_ARRAY_ELEMENTS: u64 = 3219;
pub const F_JSONB_ARRAY_ELEMENTS_OID: u32 = F_JSONB_ARRAY_ELEMENTS as u32;
pub const F_JSONB_ARRAY_ELEMENTS_TEXT: u64 = 3465;
pub const F_JSONB_ARRAY_ELEMENTS_TEXT_OID: u32 = F_JSONB_ARRAY_ELEMENTS_TEXT as u32;
pub const F_JSONB_CONTAINED: u32 = 4050;
pub const F_JSONB_CONTAINS: u32 = 4046;
pub const F_JSONB_EACH: u64 = 3208;
pub const F_JSONB_EACH_OID: u32 = F_JSONB_EACH as u32;
pub const F_JSONB_EACH_TEXT: u64 = 3932;
pub const F_JSONB_EACH_TEXT_OID: u32 = F_JSONB_EACH_TEXT as u32;
pub const F_JSONB_EQ: u32 = 4043;
pub const F_JSONB_EXISTS: u32 = 4047;
pub const F_JSONB_EXISTS_ALL: u32 = 4049;
pub const F_JSONB_EXISTS_ANY: u32 = 4048;
pub const F_JSONB_EXTRACT_PATH_TEXT: u32 = 3940;
pub const F_JSONB_OBJECT_FIELD: u32 = 3478;
pub const F_JSONB_OBJECT_FIELD_TEXT: u32 = 3214;
pub const F_JSONB_PATH_EXISTS: u32 = 4005;
pub const F_JSONB_PATH_EXISTS_OPR: u32 = 4010;
pub const F_JSONB_TO_RECORDSET: u64 = 3491;
pub const F_JSONB_TO_RECORDSET_OID: u32 = F_JSONB_TO_RECORDSET as u32;
pub const F_JSONB_TYPEOF: u32 = 3210;
pub const F_NUMERIC_INT2: u64 = 1782;
pub const F_NUMERIC_INT4: u64 = 1740;
pub const F_NUMERIC_INT4_OID: u32 = F_NUMERIC_INT4 as u32;
pub const F_NUMERIC_INT8: u64 = 1781;
pub const F_NUMERIC_JSONB: u32 = 3449;
pub const F_RANGE_CONTAINS_ELEM: u32 = 3858;
pub const F_RANGE_CONTAINS_ELEM_WORD: u64 = F_RANGE_CONTAINS_ELEM as u64;
pub const F_SUM_FLOAT4: u64 = 2110;
pub const F_SUM_FLOAT4_OID: u32 = F_SUM_FLOAT4 as u32;
pub const F_SUM_FLOAT8: u64 = 2111;
pub const F_SUM_FLOAT8_OID: u32 = F_SUM_FLOAT8 as u32;
pub const F_SUM_NUMERIC: u32 = 2114;
pub const F_SUM_NUMERIC_WORD: u64 = F_SUM_NUMERIC as u64;
pub const F_TIMESTAMPTZ_MI_INTERVAL: u32 = 1190;
pub const F_TIMESTAMPTZ_PL_INTERVAL: u32 = 1189;
pub const F_UNNEST_ANYARRAY: u32 = 2331;
pub const INDEX_VAR: u32 = (-3i32) as u32;
pub const INDEX_VAR_INT: i32 = INDEX_VAR as i32;
pub const INDEX_VAR_WORD: u64 = INDEX_VAR as u64;
pub const INNER_VAR: u32 = (-1i32) as u32;
pub const INNER_VAR_INT: i32 = INNER_VAR as i32;
pub const INTEGER_BTREE_FAM_OID: u32 = 1976;
pub const INTEGER_BTREE_FAM_OID_WORD: u64 = INTEGER_BTREE_FAM_OID as u64;
pub const IS_NOT_NULL: i32 = 1;
pub const IS_NOT_NULL_WORD: u64 = IS_NOT_NULL as u64;
pub const IS_NULL_INT: i32 = crate::abi::engine::plan::IS_NULL as i32;
pub const IS_NULL_TEST: u64 = 0;
pub const IS_NULL_TEST_ID: u32 = IS_NULL_TEST as u32;
pub const IS_TRUE: i32 = 0;
pub const IS_TRUE_WORD: u64 = IS_TRUE as u64;
pub const JOIN_INNER_INT: i32 = crate::abi::engine::plan::JOIN_INNER as i32;
pub const JOIN_LEFT_INT: i32 = crate::abi::consts::JOIN_LEFT as i32;
pub const JOIN_SEMI_INT: i32 = crate::abi::consts::JOIN_SEMI as i32;
pub const LIMIT_OPTION_COUNT_INT: i32 = crate::abi::engine::plan::LIMIT_OPTION_COUNT as i32;
pub const LIMIT_OPTION_WITH_TIES: u64 = 1;
pub const MAX_ALLOC_SIZE_WORD: u64 = crate::abi::consts::MAX_ALLOC_SIZE as u64;
pub const MONTH_CACHE_LEN: usize = 1 << 12;
pub const NOT_EXPR_INT: i32 = sift_abi::pg::NOT_EXPR as i32;
pub use NOT_EXPR_INT as NOT_EXPR;
pub const NOT_EXPR_WORD: u64 = NOT_EXPR as u64;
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
pub const OID_TIMESTAMPTZ: u32 = 1184;
pub const OID_TIMESTAMPTZ_WORD: u64 = OID_TIMESTAMPTZ as u64;
pub const OID_TSRANGE: u32 = 3908;
pub const OID_TSTZRANGE: u32 = 3910;
pub const OID_VARCHAR: u32 = 1043;
pub const OR_EXPR: u64 = 1;
pub const OR_EXPR_ID: u32 = OR_EXPR as u32;
pub const OR_EXPR_INT: i32 = OR_EXPR as i32;
pub const OUTER_VAR_INT: i32 = sift_pg_agg_exec::shared::plan::consts::OUTER_VAR as i32;
pub const PAGES_PER_SUPERBLOCK: u32 = crate::abi::consts::SIFT_SB_PAGES as u32;
pub const PARAM_EXEC_INT: i32 = crate::abi::consts::PARAM_EXEC as i32;
pub const PARAM_EXEC_WORD: u64 = crate::abi::consts::PARAM_EXEC as u64;
pub const PARAM_EXTERN_INT: i32 = crate::abi::consts::PARAM_EXTERN as i32;
pub const PARAM_EXTERN_WORD: u64 = crate::abi::consts::PARAM_EXTERN as u64;
pub const PG_COST_FUZZ: f64 = 1.01;
pub const PVC_RECURSE_AGGREGATES_LONG: i64 = crate::abi::consts::PVC_RECURSE_AGGREGATES as i64;
pub const QFEAT_EX_DIST_AGG: u8 = 1 << 1;
pub const QFEAT_EX_HAS_AGGS: u8 = 1 << 3;
pub const QFEAT_EX_HAVING_AGGS: u8 = 1 << 0;
pub const QFEAT_EX_MULTI_REL: u8 = 1 << 2;
pub const QTW_EXAMINE_RTES_BEFORE: i32 = 1 << 4;
pub const QTW_EXAMINE_RTES_BEFORE_WORD: u64 = QTW_EXAMINE_RTES_BEFORE as u64;
pub const QTW_IGNORE_CTE_SUBQUERIES: u64 = 0x02;
pub const QTW_IGNORE_CTE_SUBQUERIES_INT: i32 = QTW_IGNORE_CTE_SUBQUERIES as i32;
pub const QTW_IGNORE_JOINALIASES: u64 = 0x04;
pub const QTW_IGNORE_JOINALIASES_INT: i32 = QTW_IGNORE_JOINALIASES as i32;
pub const QTW_IGNORE_RANGE_TABLE: u64 = 0x08;
pub const QTW_IGNORE_RANGE_TABLE_INT: i32 = QTW_IGNORE_RANGE_TABLE as i32;
pub const QTW_IGNORE_RT_SUBQUERIES: u64 = 0x01;
pub const QTW_IGNORE_RT_SUBQUERIES_INT: i32 = QTW_IGNORE_RT_SUBQUERIES as i32;
pub const RELKIND_FOREIGN_TABLE: u64 = b'f' as u64;
pub const RELKIND_MATVIEW_INT: i32 = crate::abi::consts::RELKIND_MATVIEW as i32;
pub const RELKIND_MATVIEW_WORD: u64 = crate::abi::consts::RELKIND_MATVIEW as u64;
pub const RELKIND_PARTITIONED_TABLE_BYTE: u8 = crate::abi::consts::RELKIND_PARTITIONED_TABLE as u8;
pub const RELKIND_PARTITIONED_TABLE_INT: i32 = crate::abi::consts::RELKIND_PARTITIONED_TABLE as i32;
pub const RELKIND_RELATION_BYTE: u8 = crate::abi::consts::RELKIND_RELATION as u8;
pub const RELKIND_RELATION_INT: i32 = crate::abi::consts::RELKIND_RELATION as i32;
pub const RELKIND_RELATION_WORD: u64 = crate::abi::consts::RELKIND_RELATION as u64;
pub const RELKIND_VIEW: u64 = b'v' as u64;
pub const RELOPT_BASEREL_ID: u32 = crate::abi::consts::RELOPT_BASEREL as u32;
pub const RELOPT_BASEREL_INT: i32 = crate::abi::consts::RELOPT_BASEREL as i32;
pub const RELOPT_JOINREL_ID: u32 = crate::abi::engine::plan::RELOPT_JOINREL as u32;
pub const RELOPT_JOINREL_INT: i32 = crate::abi::engine::plan::RELOPT_JOINREL as i32;
pub const RELOPT_OTHER_MEMBER_REL_ID: u32 =
    crate::abi::engine::plan::RELOPT_OTHER_MEMBER_REL as u32;
pub const ROW_EXCLUSIVE_LOCK_LONG: i64 = crate::abi::consts::ROW_EXCLUSIVE_LOCK as i64;
pub const RTE_CTE_INT: i32 = crate::abi::consts::RTE_CTE as i32;
pub const RTE_FUNCTION_ID: u32 = crate::abi::consts::RTE_FUNCTION as u32;
pub const RTE_FUNCTION_INT: i32 = crate::abi::consts::RTE_FUNCTION as i32;
pub const RTE_RELATION_INT: i32 = crate::abi::consts::RTE_RELATION as i32;
pub const RTE_RELATION_WORD: u64 = crate::abi::consts::RTE_RELATION as u64;
pub const RTE_SUBQUERY_INT: i32 = crate::abi::consts::RTE_SUBQUERY as i32;
pub const RTE_SUBQUERY_WORD: u64 = crate::abi::consts::RTE_SUBQUERY as u64;
pub const SAGG_EMPTY_ALL: u32 = 2;
pub const SAGG_EMPTY_FIRST: u32 = 1;
pub const SAGG_E_EACH_TEXT: u32 = 8;
pub const SAGG_E_OBJECT_KEYS: u32 = 4;
pub const SAGG_E_UNNEST: u32 = 0;
pub const SAGG_JX_VALUE_ID: u32 = sift_pg_f2_storage::consts::SAGG_JX_VALUE as u32;
pub const SAGG_J_FULL_EQUI: u32 = 7;
pub const SAGG_J_RANGE_RIGHT: u32 = 10;
pub const SAGG_J_RIGHT_ANTI: u32 = 11;
pub const SAGG_J_RIGHT_EQUI: u32 = 6;
pub const SCOPE_TOPK_MAX_KEYS: i32 = 64;
pub const SCP_EQ: i32 = 4;
pub const SCP_IN: i32 = 5;
pub const SCP_RANGE: i32 = 6;
pub const SELF_ITEM_POINTER_ATTNO: i16 = -1;
pub const SELF_ITEM_POINTER_ATTNO_INT: i32 = SELF_ITEM_POINTER_ATTNO as i32;
pub const SELF_ITEM_PTR_ATTNO: i16 = -1;
pub const SELF_ITEM_PTR_ATTNO_LONG: i64 = SELF_ITEM_PTR_ATTNO as i64;
pub const SHQ_EXISTS: i32 = 10;
pub const SHQ_EXISTS_LONG: i64 = SHQ_EXISTS as i64;
pub const SHQ_RESIDUAL: i32 = 9;
pub const SHQ_RESIDUAL_LONG: i64 = SHQ_RESIDUAL as i64;
pub const SIFT_ADMIT_DENY_ID: u32 = crate::abi::consts::SIFT_ADMIT_DENY as u32;
pub const SIFT_AGG_ARM_SINGLE: &[u8] = b"single\0";
pub const SIFT_AGG_BQ_RELID_INT: i32 = crate::abi::consts::SIFT_AGG_BQ_RELID as i32;
pub const SIFT_AGG_BQ_RELID_WORD: u64 = crate::abi::consts::SIFT_AGG_BQ_RELID as u64;
pub const SIFT_AGG_CARD_TRUST: f64 = 0.5;
pub const SIFT_AGG_ELEM_PRESENT: i32 = crate::abi::consts::SIFT_AGG_ELEM_VATT - 1;
pub const SIFT_AGG_ELEM_PRESENT_ATTNO: i16 = SIFT_AGG_ELEM_PRESENT as i16;
pub const SIFT_AGG_JTYPE_VATT_ATTNO: i16 = SIFT_AGG_JTYPE_VATT as i16;
pub const SIFT_AGG_MAX_KEYS_INT: i32 = sift_pg_agg_exec::consts::SIFT_AGG_MAX_KEYS as i32;
pub const SIFT_AGG_PGX_INTS: i64 = 5;
pub const SIFT_AGG_PGX_INTS_INT: i32 = SIFT_AGG_PGX_INTS as i32;
pub const SIFT_AGG_PGX_RELID_WORD: u64 =
    sift_pg_agg_exec::shared::plan::consts::SIFT_AGG_PGX_RELID as u64;
pub const SIFT_AGG_REFUSE_JSON_ORDER: u32 = 12;
pub const SIFT_AGG_SCALE_DATUM_ATTNO: i16 = crate::abi::consts::SIFT_AGG_SCALE_DATUM as i16;
pub const SIFT_AGG_UNIQUE_KEYS: usize = 32;
pub const SIFT_AGG_XFLAG_VATT_ATTNO: i16 = sift_pg_agg_exec::consts::SIFT_AGG_XFLAG_VATT as i16;
pub const SIFT_AMEM_DIST_ID: u32 = sift_pg_agg_exec::consts::SIFT_AMEM_DIST as u32;
pub const SIFT_AMEM_GROUP_ID: u32 = sift_pg_agg_exec::consts::SIFT_AMEM_GROUP as u32;
pub const SIFT_ARR_INT4_WORD: u64 = crate::abi::consts_shared::SIFT_ARR_INT4 as u64;
pub const SIFT_ARR_TEXT_WORD: u64 = crate::abi::consts_shared::SIFT_ARR_TEXT as u64;
pub const SIFT_BIND_SCORE_WORD: u64 = sift_pg_base::abi::consts::SIFT_BIND_SCORE as u64;
pub use SIFT_BIND_SCORE_WORD as SIFT_BIND_SCORE;
pub const SIFT_BIND_SCORE_LONG: i64 = SIFT_BIND_SCORE as i64;
pub use sift_pg_base::abi::consts::SIFT_GATHER_NONE;
pub const SIFT_HT_MIN_SLOTS_WORD: u64 = sift_pg_agg_exec::consts::SIFT_HT_MIN_SLOTS as u64;
pub const SIFT_HYB_ARRAY_GUESS: f64 = 10.0;
pub const SIFT_LIKE_OTHER: u32 = 0;
pub const SIFT_MEM_EXACT_BLOCK_WORD: u64 = crate::abi::consts_shared::SIFT_MEM_EXACT_BLOCK as u64;
pub const SIFT_MK_DERIVED_REFRESH_BYTE: u8 = crate::abi::consts::SIFT_MK_DERIVED_REFRESH as u8;
pub const SIFT_MSTEP_DEFERRED_INT: i32 = crate::abi::consts::SIFT_MSTEP_DEFERRED as i32;
pub const SIFT_MSTEP_DONE_INT: i32 = crate::abi::consts::SIFT_MSTEP_DONE as i32;
pub const SIFT_MSTEP_MORE_INT: i32 = crate::abi::consts::SIFT_MSTEP_MORE as i32;
pub const SIFT_MUNIT_MONTH_ID: u32 = sift_pg_f2_storage::consts::SIFT_MUNIT_MONTH as u32;
pub const SIFT_OPEN_OPS: f64 = 40000.0;
pub use sift_pg_base::abi::consts::SIFT_RADIX_DSM_POOL_MAX_BYTES;
pub const SIFT_RADIX_DSM_POOL_MAX_BYTES_COST: f64 = SIFT_RADIX_DSM_POOL_MAX_BYTES as f64;
pub use sift_pg_base::abi::consts::SIFT_RADIX_DSM_POOL_MAX_BYTES_WORD;
pub const SIFT_RADIX_MAX_WORKERS_INT: i32 = sift_pg_agg_exec::consts::SIFT_RADIX_MAX_WORKERS as i32;
pub const SIFT_SLDIM_DICT: u32 = 1;
pub const SIFT_SLDIM_DICT_BYTE: u8 = SIFT_SLDIM_DICT as u8;
pub const SIFT_SLDIM_INT: u32 = 0;
pub const SIFT_SLDIM_INT_BYTE: u8 = SIFT_SLDIM_INT as u8;
pub const SIFT_SUBSELECT_RUN_OPS: f64 = 60.0;
pub const SKEY_BYTES: usize = 72;
pub const SK_SEARCHNULL_WORD: u64 = sift_pg_f2_storage::storage::abi::consts::SK_SEARCHNULL as u64;
pub const SSO_EMPTY: u64 = 1;
pub const SSO_SCAN_WORD: u64 = sift_pg_agg_exec::consts::SSO_SCAN as u64;
pub use sift_abi::agg::DERIVE_ARITH as SVD_ARITH;
pub const TAG_BOOLTEST: u64 = 8;
pub const TAG_LIST: u64 = 38;
pub const TAG_LIST_INT: i32 = TAG_LIST as i32;
pub const TAG_SAOP: u64 = 9;
pub const TAG_SUBLINK: u64 = 14;
pub const TAG_SUBLINK_INT: i32 = TAG_SUBLINK as i32;
pub const TEXT_BTREE_FAM_OID: u32 = 1994;
pub const TEXT_BTREE_FAM_OID_WORD: u64 = TEXT_BTREE_FAM_OID as u64;
pub const UUID_LEN_ID: u32 = crate::abi::consts::UUID_LEN as u32;
pub const VEXPR_FLAG_NEGATE: u16 = 64;
#[cfg(feature = "host-pg")]
pub const PG_LIMIT_COUNT_WORD: u64 = sift_pg_agg_exec::abi::par::PG_LIMIT_COUNT as u64;
#[cfg(feature = "host-pg")]
pub const SAGG_P_RADIX_GROUPED_INT: i32 = sift_pg_agg_exec::abi::par::SAGG_P_RADIX_GROUPED as i32;
#[cfg(feature = "host-pg")]
pub const SAGG_P_RADIX_UNGROUPED_DIST_INT: i32 =
    sift_pg_agg_exec::abi::par::SAGG_P_RADIX_UNGROUPED_DIST as i32;
#[cfg(feature = "host-pg")]
pub const SAGG_P_ROWS_INT: i32 = sift_pg_agg_exec::abi::par::SAGG_P_ROWS as i32;
#[cfg(feature = "host-pg")]
pub const SAGG_P_TWO_STAGE_INT: i32 = sift_pg_agg_exec::abi::par::SAGG_P_TWO_STAGE as i32;
#[cfg(feature = "host-pg")]
pub const SIFT_AGG_IXPR_VATT_INT: i32 = sift_pg_agg_exec::abi::par::SIFT_AGG_IXPR_VATT as i32;
#[cfg(feature = "host-pg")]
pub const SIFT_AGG_PARAM_ROWS_ID: u32 = sift_pg_agg_exec::abi::par::SIFT_AGG_PARAM_ROWS as u32;
#[cfg(feature = "host-pg")]
pub const SIFT_COL_ARRLEN_LANES_BYTE: u8 =
    sift_pg_core::sys::root::col::abi::SIFT_COL_ARRLEN_LANES as u8;
#[cfg(feature = "host-pg")]
pub const SIFT_FUSED_MAX_ARMS_INT: i32 = sift_pg_agg_exec::group::abi::SIFT_FUSED_MAX_ARMS as i32;
#[cfg(feature = "host-pg")]
pub const SIFT_PAR_MIN_GRANULES_PER_W_COST: f64 =
    sift_pg_agg_exec::abi::par::SIFT_PAR_MIN_GRANULES_PER_W as f64;
#[cfg(feature = "host-pg")]
pub const SIFT_RADIX_CHUNK_SIZE_COST: f64 =
    sift_pg_agg_exec::abi::par::SIFT_RADIX_CHUNK_SIZE as f64;
#[cfg(feature = "host-pg")]
pub const SSO_DONE_INT: i32 = sift_pg_agg_exec::scan::exec::SSO_DONE as i32;
#[cfg(feature = "host-pg")]
pub const SSO_DONE_WORD: u64 = sift_pg_agg_exec::scan::exec::SSO_DONE as u64;
#[cfg(feature = "host-pg")]
pub const VEXPR_ADD_ID: u32 = sift_pg_agg_exec::vexpr::types::VEXPR_ADD as u32;
#[cfg(feature = "host-pg")]
pub const VEXPR_DIV_ID: u32 = sift_pg_agg_exec::vexpr::types::VEXPR_DIV as u32;
#[cfg(feature = "host-pg")]
pub const VEXPR_MOD_ID: u32 = sift_pg_agg_exec::vexpr::types::VEXPR_MOD as u32;
#[cfg(feature = "host-pg")]
pub const VEXPR_MUL_ID: u32 = sift_pg_agg_exec::vexpr::types::VEXPR_MUL as u32;
#[cfg(feature = "host-pg")]
pub const VEXPR_NEG_ID: u32 = sift_pg_agg_exec::vexpr::types::VEXPR_NEG as u32;
#[cfg(feature = "host-pg")]
pub const VEXPR_SUB_ID: u32 = sift_pg_agg_exec::vexpr::types::VEXPR_SUB as u32;
