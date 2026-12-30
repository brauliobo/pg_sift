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
pub use sift_f2_agg::map_preagg::contract_emit::SPO_EQ;
pub use sift_pg_agg_abi::consts::SIFT_FUSE_MAX_SPANS;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::abi::par::SAGG_OUT_KEY;
pub use sift_pg_agg_exec::consts::{PG_CATALOG_NAMESPACE, SVX_CONST, SVX_NULL};
pub use sift_pg_agg_exec::shared::plan::consts::{
    OUTER_VAR, PVC_RECURSE_PLACEHOLDERS, SDB_OK, SIFT_AGG_PGX_RELID, SSC_INT, SVD_NUM_EXPR,
    TAG_AGGREF, TAG_BOOLEXPR, TAG_CONST, TAG_FUNCEXPR, TAG_NULLTEST, TAG_OPEXPR, TAG_PARAM,
    TAG_PHV, TAG_VAR, TAG_WINDOWFUNC,
};
pub use sift_pg_base::abi::consts_shared::JOINED_DIMENSION as SIFT_AGG_JOINED_DIM;
pub use sift_pg_base::abi::engine::plan::{
    AGG_REFUSE_NO_SOURCE, CMD_SELECT, IS_NULL, JOIN_INNER, LIMIT_OPTION_COUNT, RELOPT_JOINREL,
    RELOPT_OTHER_MEMBER_REL,
};
pub use sift_plan_ir::plan_consts::*;
pub use sift_planner::fusion_safety::SAGG_E_EACH;
pub const ACCESS_SHARE_LOCK_LONG: i64 = crate::abi::consts::ACCESS_SHARE_LOCK as i64;
pub use sift_pg_base::abi::consts::AGG_REFUSE_KEY;
pub const ARRAY_SUBLINK_INT: i32 = crate::abi::consts::ARRAY_SUBLINK as i32;
pub const BT_EQUAL_STRAT: u64 = sift_scope_plan::window::BT_EQUAL as u64;
pub const CMD_SELECT_INT: i32 = crate::abi::engine::plan::CMD_SELECT as i32;
pub const C_COLLATION_OID_WORD: u64 = crate::abi::consts_shared::C_COLLATION_OID as u64;
pub const DATEVAL_NOBEGIN_LONG: i64 = crate::abi::consts_shared::DATEVAL_NOBEGIN as i64;
pub const F_INT2EQ_WORD: u64 = crate::abi::consts_shared::F_INT2EQ as u64;
pub const F_INT4EQ_WORD: u64 = crate::abi::consts_shared::F_INT4EQ as u64;
pub const F_INT8EQ_WORD: u64 = crate::abi::consts_shared::F_INT8EQ as u64;
pub const IS_NULL_INT: i32 = crate::abi::engine::plan::IS_NULL as i32;
pub const JOIN_INNER_INT: i32 = crate::abi::engine::plan::JOIN_INNER as i32;
pub const JOIN_LEFT_INT: i32 = crate::abi::consts::JOIN_LEFT as i32;
pub const JOIN_SEMI_INT: i32 = crate::abi::consts::JOIN_SEMI as i32;
pub const LIMIT_OPTION_COUNT_INT: i32 = crate::abi::engine::plan::LIMIT_OPTION_COUNT as i32;
pub const MAX_ALLOC_SIZE_WORD: u64 = crate::abi::consts::MAX_ALLOC_SIZE as u64;
pub const NOT_EXPR_INT: i32 = sift_abi::pg::NOT_EXPR as i32;
pub use NOT_EXPR_INT as NOT_EXPR;
pub const OUTER_VAR_INT: i32 = sift_pg_agg_exec::shared::plan::consts::OUTER_VAR as i32;
pub const PAGES_PER_SUPERBLOCK: u32 = crate::abi::consts::SIFT_SB_PAGES as u32;
pub const PARAM_EXEC_INT: i32 = crate::abi::consts::PARAM_EXEC as i32;
pub const PARAM_EXEC_WORD: u64 = crate::abi::consts::PARAM_EXEC as u64;
pub const PARAM_EXTERN_INT: i32 = crate::abi::consts::PARAM_EXTERN as i32;
pub const PARAM_EXTERN_WORD: u64 = crate::abi::consts::PARAM_EXTERN as u64;
pub const PVC_RECURSE_AGGREGATES_LONG: i64 = crate::abi::consts::PVC_RECURSE_AGGREGATES as i64;
pub const RELKIND_MATVIEW_INT: i32 = crate::abi::consts::RELKIND_MATVIEW as i32;
pub const RELKIND_MATVIEW_WORD: u64 = crate::abi::consts::RELKIND_MATVIEW as u64;
pub const RELKIND_PARTITIONED_TABLE_BYTE: u8 = crate::abi::consts::RELKIND_PARTITIONED_TABLE as u8;
pub const RELKIND_PARTITIONED_TABLE_INT: i32 = crate::abi::consts::RELKIND_PARTITIONED_TABLE as i32;
pub const RELKIND_RELATION_BYTE: u8 = crate::abi::consts::RELKIND_RELATION as u8;
pub const RELKIND_RELATION_INT: i32 = crate::abi::consts::RELKIND_RELATION as i32;
pub const RELKIND_RELATION_WORD: u64 = crate::abi::consts::RELKIND_RELATION as u64;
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
pub const SAGG_JX_VALUE_ID: u32 = sift_pg_base::abi::consts_shared::JOIN_VALUE as u32;
pub const SIFT_ADMIT_DENY_ID: u32 = crate::abi::consts::SIFT_ADMIT_DENY as u32;
pub const SIFT_AGG_BQ_RELID_INT: i32 = crate::abi::consts::SIFT_AGG_BQ_RELID as i32;
pub const SIFT_AGG_BQ_RELID_WORD: u64 = crate::abi::consts::SIFT_AGG_BQ_RELID as u64;
pub const SIFT_AGG_ELEM_PRESENT: i32 = crate::abi::consts::SIFT_AGG_ELEM_VATT - 1;
pub const SIFT_AGG_MAX_KEYS_INT: i32 = sift_pg_agg_exec::consts::SIFT_AGG_MAX_KEYS as i32;
pub const SIFT_AGG_PGX_RELID_WORD: u64 =
    sift_pg_agg_exec::shared::plan::consts::SIFT_AGG_PGX_RELID as u64;
pub const SIFT_AGG_SCALE_DATUM_ATTNO: i16 = crate::abi::consts::SIFT_AGG_SCALE_DATUM as i16;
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
pub const SIFT_MEM_EXACT_BLOCK_WORD: u64 = crate::abi::consts_shared::SIFT_MEM_EXACT_BLOCK as u64;
pub const SIFT_MK_DERIVED_REFRESH_BYTE: u8 = crate::abi::consts::SIFT_MK_DERIVED_REFRESH as u8;
pub const SIFT_MSTEP_DEFERRED_INT: i32 = crate::abi::consts::SIFT_MSTEP_DEFERRED as i32;
pub const SIFT_MSTEP_DONE_INT: i32 = crate::abi::consts::SIFT_MSTEP_DONE as i32;
pub const SIFT_MSTEP_MORE_INT: i32 = crate::abi::consts::SIFT_MSTEP_MORE as i32;
pub const SIFT_MUNIT_MONTH_ID: u32 = sift_pg_base::abi::consts_shared::MONTH_UNIT as u32;
pub use sift_pg_base::abi::consts::SIFT_RADIX_DSM_POOL_MAX_BYTES;
pub const SIFT_RADIX_DSM_POOL_MAX_BYTES_COST: f64 = SIFT_RADIX_DSM_POOL_MAX_BYTES as f64;
pub use sift_pg_base::abi::consts::SIFT_RADIX_DSM_POOL_MAX_BYTES_WORD;
pub const SIFT_RADIX_MAX_WORKERS_INT: i32 = sift_pg_agg_exec::consts::SIFT_RADIX_MAX_WORKERS as i32;
pub const SK_SEARCHNULL_WORD: u64 = sift_col_am::preds::SK_SEARCHNULL as u64;
pub const SSO_SCAN_WORD: u64 = sift_pg_agg_exec::consts::SSO_SCAN as u64;
pub use sift_abi::agg::DERIVE_ARITH as SVD_ARITH;
pub const UUID_LEN_ID: u32 = crate::abi::consts::UUID_LEN as u32;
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
pub const BT_EQUAL_STRAT_INT: i32 = BT_EQUAL_STRAT as i32;
pub const NOT_EXPR_WORD: u64 = NOT_EXPR as u64;
pub const SIFT_AGG_ELEM_PRESENT_ATTNO: i16 = SIFT_AGG_ELEM_PRESENT as i16;
pub const SIFT_AGG_JTYPE_VATT_ATTNO: i16 = SIFT_AGG_JTYPE_VATT as i16;
