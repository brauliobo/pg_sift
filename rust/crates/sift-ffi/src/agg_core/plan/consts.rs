//! Shared C-ABI constants for `agg_core::plan`.

#[allow(unused_imports)]
pub(crate) use crate::abi::consts::AGG_REFUSE_COST;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::AGG_REFUSE_DETACHED;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::AGGKIND_NORMAL;
pub(crate) const AGG_REFUSE_JOIN: u32 = 12;
pub(crate) const AGG_REFUSE_KEY: u32 = 5;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::AGG_REFUSE_NONE;
pub(crate) const AGG_REFUSE_NO_SOURCE: u32 = 2;
pub(crate) const AGG_REFUSE_OTHER: u32 = 1;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::AGG_REFUSE_PREDICATE;
pub(crate) const AGG_REFUSE_SCOPE: u32 = 9;
pub(crate) const AGG_REFUSE_WHERE: u32 = 3;
pub(crate) const AND_EXPR: u64 = 0;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::BMS_SINGLETON;
pub(crate) const BOOL_IS_TRUE: u64 = 0;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::BTREE_AM_OID;
pub(crate) const BT_EQUAL_STRAT: u64 = 3;
pub(crate) const CMD_SELECT: u64 = 1;
pub(crate) const CMD_UTILITY: u64 = 6;
pub(crate) const CTE_MAX_COPIES: i32 = 32;
pub(crate) const CTE_MAX_NESTED_COPIES: i32 = 8;
pub(crate) const F_DATE_PART_TEXT_DATE: u32 = 1384;
pub(crate) const F_DATE_PART_TEXT_TIMESTAMP: u32 = 2021;
pub(crate) const F_DATE_PART_TEXT_TIMESTAMPTZ: u32 = 1171;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::F_DATE_TIMESTAMP;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::F_DATE_TIMESTAMPTZ;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::F_DATE_TRUNC_TEXT_TIMESTAMP;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::F_DATE_TRUNC_TEXT_TIMESTAMPTZ;
pub(crate) const F_DATE_TRUNC_TEXT_TIMESTAMPTZ_TEXT: u32 = 1284;
pub(crate) const F_EQSEL: u64 = 101;
pub(crate) const F_EXTRACT_TEXT_DATE: u32 = 6199;
pub(crate) const F_EXTRACT_TEXT_TIMESTAMP: u32 = 6202;
pub(crate) const F_EXTRACT_TEXT_TIMESTAMPTZ: u32 = 6203;
pub(crate) const F_FLOAT8MUL: u64 = 216;
pub(crate) const F_FLOAT8_FLOAT4: u64 = 311;
pub(crate) const F_FLOAT8_INT2: u64 = 235;
pub(crate) const F_FLOAT8_INT4: u64 = 316;
pub(crate) const F_FLOAT8_INT8: u64 = 482;
pub(crate) const F_INT2EQ: u64 = 63;
pub(crate) const F_INT4EQ: u64 = 65;
pub(crate) const F_INT4_INT2: u64 = 313;
pub(crate) const F_INT8EQ: u64 = 467;
pub(crate) const F_INT8_INT2: u64 = 754;
pub(crate) const F_INT8_INT4: u64 = 481;
pub(crate) const F_JSONB_ARRAY_ELEMENTS: u64 = 3219;
pub(crate) const F_JSONB_ARRAY_ELEMENTS_TEXT: u64 = 3465;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::F_JSONB_ARRAY_LENGTH;
pub(crate) const F_JSONB_EACH: u64 = 3208;
pub(crate) const F_JSONB_EACH_TEXT: u64 = 3932;
pub(crate) const F_JSONB_EXISTS: u32 = 4047;
pub(crate) const F_JSONB_OBJECT_FIELD: u32 = 3478;
pub(crate) const F_JSONB_OBJECT_FIELD_TEXT: u32 = 3214;
pub(crate) const F_JSONB_TO_RECORDSET: u64 = 3491;
pub(crate) const F_NUMERIC_INT2: u64 = 1782;
pub(crate) const F_NUMERIC_INT4: u64 = 1740;
pub(crate) const F_NUMERIC_INT8: u64 = 1781;
pub(crate) const F_SUM_FLOAT4: u64 = 2110;
pub(crate) const F_SUM_FLOAT8: u64 = 2111;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::F_TEXTEQ;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::F_TIMESTAMP_DATE;
pub(crate) const INNER_VAR: u32 = (-1i32) as u32;
pub(crate) const INTEGER_BTREE_FAM_OID: u32 = 1976;
pub(crate) const IS_NULL: u64 = 0;
pub(crate) const IS_NULL_TEST: u64 = 0;
pub(crate) const JOIN_INNER: u64 = 0;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::JOIN_LEFT;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::JOIN_SEMI;
pub(crate) const LIMIT_OPTION_COUNT: u64 = 0;
pub const MAX_ALLOC_SIZE: u64 = 0x3fff_ffff;
pub(crate) const OR_EXPR: u64 = 1;
pub(crate) const OUTER_VAR: u32 = (-2i32) as u32;
pub(crate) const PARAM_EXEC: u64 = 1;
pub(crate) const PARAM_EXTERN: u64 = 0;
pub(crate) const PG_CATALOG_NAMESPACE: u32 = 11;
pub(crate) const PG_COST_FUZZ: f64 = 1.01;
pub(crate) const QFEAT_EX_DIST_AGG: u8 = 1 << 1;
pub(crate) const QFEAT_EX_HAS_AGGS: u8 = 1 << 3;
pub(crate) const QFEAT_EX_HAVING_AGGS: u8 = 1 << 0;
pub(crate) const QFEAT_EX_MULTI_REL: u8 = 1 << 2;
pub(crate) const QTW_EXAMINE_RTES_BEFORE: i32 = 1 << 4;
pub(crate) const RELKIND_FOREIGN_TABLE: u64 = b'f' as u64;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::RELKIND_PARTITIONED_TABLE;
pub(crate) const RELKIND_VIEW: u64 = b'v' as u64;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::RELOPT_BASEREL;
pub(crate) const RELOPT_JOINREL: u64 = 1;
pub(crate) const RELOPT_OTHER_MEMBER_REL: u64 = 2;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::RTE_CTE;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::RTE_FUNCTION;
pub(crate) const RTE_RELATION: u64 = 0;
pub(crate) const RTE_SUBQUERY: u64 = 1;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::RTE_VALUES;
pub const SAGG_J_FULL_EQUI: u32 = 7;
pub const SAGG_J_RANGE_RIGHT: u32 = 10;
pub const SAGG_J_RIGHT_ANTI: u32 = 11;
pub const SAGG_J_RIGHT_EQUI: u32 = 6;
pub(crate) const SCP_EQ: i32 = 4;
pub(crate) const SCP_IN: i32 = 5;
pub(crate) const SCP_RANGE: i32 = 6;
pub(crate) const SELF_ITEM_POINTER_ATTNO: i16 = -1;
pub(crate) const SIFT_AGG_CARD_TRUST: f64 = 0.5;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_AGG_JVIRT_SPAN;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_AGG_JVIRT_VATT;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_AGG_MAX_COLS;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_CSTAT_HAS_MSTATS;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_CSTAT_HAS_NDV;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_CSTAT_HAS_RANGE;
pub(crate) const SIFT_FUSE_MAX_SPANS: usize = 32;
pub(crate) const SIFT_HYB_ARRAY_GUESS: f64 = 10.0;
pub(crate) const SIFT_OPEN_OPS: f64 = 40000.0;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_STAR_MAX_DIMS;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_STAR_MAX_KEYS;
pub(crate) const SIFT_SUBSELECT_RUN_OPS: f64 = 60.0;
pub(crate) const SIFT_TIDB_POINT_MAX: f64 = 256.0;
pub(crate) const TAG_BOOLEXPR: u64 = 6;
pub(crate) const TAG_BOOLTEST: u64 = 8;
pub(crate) const TAG_CONST: u64 = 2;
pub(crate) const TAG_FUNCEXPR: u64 = 5;
pub(crate) const TAG_NULLTEST: u64 = 7;
pub(crate) const TAG_OPEXPR: u64 = 4;
pub(crate) const TAG_SAOP: u64 = 9;
pub(crate) const TAG_SUBLINK: u64 = 14;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::TEXTARRAYOID;
