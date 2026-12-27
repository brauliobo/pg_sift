use core::ffi::c_int;
pub const AGG_DCAP_BLOCK: u8 = 1 << 7;
pub const AGG_SCAN_SIZE: usize = 6208;
pub const BTEQUAL: u16 = 3;
pub const BTGREATER: u16 = 5;
pub const BTGREATEREQUAL: u16 = 4;
pub const BTLESS: u16 = 1;
pub const BTLESSEQUAL: u16 = 2;
pub use sift_pg_agg_plan::plan::abi::rewrite::FIRST_LOW_INVALID_HEAP_ATTNO;
pub use sift_pg_base::abi::consts::{DATERANGEOID, ERRCODE_INVALID_PARAMETER_VALUE};
pub use sift_pg_base::abi::consts_shared::ERRCODE_UNDEFINED_COLUMN;
pub const F_LOWER_ANYRANGE: u32 = 3848;
pub const F_RANGE_CONTAINED_BY: u32 = 3861;
pub const F_RANGE_CONTAINS: u32 = 3859;
pub const RANGE_CONTAINS_ELEM_OID: u32 = 3858;
pub const F_RANGE_OVERLAPS: u32 = 3857;
pub const F_UPPER_ANYRANGE: u32 = 3849;
pub const INT8LESS_OP: u32 = 412;
pub const OFF_AS_BS: usize = 384;
pub const OFF_AS_EMIT: usize = 24;
pub const OFF_AS_GATE: usize = 5352;
pub const OFF_AS_GRANS: usize = 5960;
pub const OFF_AS_GROUP: usize = 8;
pub const OFF_AS_HOST: usize = 328;
pub const OFF_AS_IS_TABLE: usize = 320;
pub const OFF_AS_MEMBERS: usize = 232;
pub const OFF_AS_PIPE: usize = 5264;
pub const OFF_AS_ROUTER: usize = 5368;
pub const OFF_AS_ROWS: usize = 16;
pub const OFF_AS_ROWS_REL: usize = 136;
pub const OFF_AS_ROWS_SNAP: usize = 144;
pub const OFF_AS_SCOPE_MEMBER: usize = 264;
pub const OFF_AS_SPEC: usize = 0;
pub const OFF_AS_STATS: usize = 48;
pub const OFF_AS_STORE_SCAN: usize = 5392;
pub const OFF_AS_UNSAT: usize = 5400;
pub const OFF_ORDROW_RET: usize = 48;
pub const OFF_SPEC_CPU_ROWS: usize = 0;
pub const OFF_SPEC_TID_RANGE: usize = 26496;
pub const OFF_STATS_BATCHES: usize = 0;
pub use sift_pg_base::abi::consts::RELKIND_MATVIEW;
pub use sift_pg_f2_storage::consts::{RELKIND_INDEX, RELKIND_RELATION, SAGG_J_RANGE_SMALL};
pub const SAGG_P_MAX: usize = 32;
pub const SCANKEY_SIZE: usize = 72;
pub use sift_pg_base::abi::consts::SIFT_AGG_JMEMBER_VATT;
pub use sift_pg_f2_storage::consts::{SIFT_AGG_MAX_KEYS, SIFT_AGG_MAX_SETS};
pub(crate) use sift_pg_f2_storage::storage::abi::consts::SIFT_CCM_LAYER;
pub const SIFT_CCM_NONE: u8 = 1;
pub use sift_pg_base::abi::consts::SIFT_CDCOL_GROUP_REPLACE;
pub(crate) use sift_pg_f2_storage::storage::abi::consts::SIFT_CHINT_NUM64;
pub const SIFT_COLW_R_CONTAINED: i32 = 17;
pub use sift_pg_base::abi::consts::SIFT_COLW_R_CONTAINS;
pub const SIFT_COLW_R_ELEM: i32 = 24;
pub const SIFT_COLW_R_OVERLAPS: i32 = 18;
pub use sift_pg_base::abi::consts::SIFT_COL_SHAPE_PREDS;
pub use sift_pg_f2_storage::consts::SIFT_DYNP_I64_EQ;
pub(crate) use sift_pg_f2_storage::storage::abi::consts::SIFT_DERIVED_HAS_WHERE_EXC;
pub const SIFT_DYNP_I64_RANGE: i32 = 0;
pub use sift_pg_base::abi::consts::SIFT_PART_ID_ANY;
pub use sift_pg_base::abi::consts_shared::SIFT_KEY_PRED_LE;
pub use sift_pg_f2_storage::consts::{
    SIFT_DYNP_STR_EQ, SIFT_FORMAT2_MAJOR, SIFT_GVIS_HEAP, SIFT_GVIS_SETTLED, SIFT_KEY_PRED_GE,
    SIFT_KEY_PRED_GT, SIFT_KEY_PRED_LT, SIFT_MUNIT_MONTH,
};
pub(crate) use sift_pg_f2_storage::storage::abi::consts::{
    SIFT_KEY_PLAN_EMPTY, SIFT_KEY_PLAN_FULL,
};
pub const SIFT_PART_READ_PAGE_SZ: usize = 8240;
pub use sift_pg_f2_storage::consts::{
    SIFT_PDIM_DATE_DAY, SIFT_PREAGG_GRANULE, SIFT_PREAGG_PART, SIFT_PREAGG_UNIT_SINGLE_GRAN,
    SIFT_PREAGG_UNIT_WHOLE_PART,
};
pub(crate) use sift_pg_f2_storage::storage::abi::consts::SIFT_PF_WINDOW_GRANULES;
pub const SIFT_PROJLINK_HAS_WHERE_EXC: u32 = 2;
pub const SIFT_ROW_BOUNDS_MAX: usize = 4;
pub use sift_pg_f2_storage::consts::{SIFT_VET_NONE, SIFT_VET_VM, SIFT_VIS_PART_SETTLED_DV};
pub(crate) use sift_pg_f2_storage::storage::abi::consts::SK_ISNULL;
pub const SK_ROW_END: i32 = 0x0010;
pub const SK_ROW_HEADER: i32 = 0x0004;
pub use sift_pg_agg_plan::plan::abi::unnest::{
    STWO_KEY_DERIVE, STWO_KEY_DIM, STWO_KEY_ELEM, STWO_KEY_JEXPR,
};
pub use sift_pg_base::abi::consts::SPO_IN;
pub use sift_pg_f2_scope::scope::unnest::run::abi::UN_SK_SEARCHNOTNULL as SK_SEARCHNOTNULL;
pub use sift_pg_f2_storage::consts::{SK_SEARCHARRAY, STWO_KEY_CONST};
pub(crate) use sift_pg_f2_storage::storage::abi::consts::SK_SEARCHNULL;
pub const STWO_KEY_NONE: u8 = 0;
pub use sift_pg_f2_storage::consts::{STWO_KEY_RDIM_PAY, STWO_KEY_SPINE};
pub const TEXT_EQ_OP: u32 = 98;
pub const TSRANGEOID: u32 = 3908;
pub const TSTZRANGEOID: u32 = 3910;
pub const AGG_DCAP_COUNT: u8 = 1 << 3;
pub const AGG_DCAP_DIST: u8 = 1 << 1;
pub const AGG_DCAP_FILTER: u8 = 1 << 2;
pub const AGG_DCAP_GROUP: u8 = 1 << 0;
pub const ASRC_COND_STREAM: u32 = 6;
pub const ASRC_DIM: u32 = 2;
pub const ASRC_DIM_DIST: u32 = 5;
pub const ASRC_DIST: u32 = 3;
pub const ASRC_HLL: u32 = 4;
pub const ASRC_MEAS: u32 = 1;
pub const ASRC_RESIDUAL: u32 = 7;
pub use sift_pg_base::abi::consts_shared::BTEQUAL_STRAT as BT_EQUAL_STRATEGY;
pub const DIST_SRC_DIM: u8 = 1;
pub const DIST_SRC_LIST: u8 = 3;
pub const DIST_SRC_NONE: u8 = 0;
pub const DIST_SRC_ZONE_CONST: u8 = 2;
pub use sift_pg_base::abi::consts::{
    F_JSONB_ARRAY_LENGTH, F_LOWER_TEXT, FIRST_LOW_INVALID_HEAP_ATT,
};
pub use sift_pg_f2_storage::consts::FIRST_LOW_INVALID_HEAP_ATTNUM;
pub const HEAP_TABLE_AM_OID: u32 = 2;
pub const MAP_BIN_COUNT: c_int = 16;
pub const MAP_DIST_ONLY: c_int = -100;
pub const MAP_ROWS_COUNT: c_int = -101;
pub const MAP_ROWS_ONLY: c_int = -1;
pub const MJ_SRC_ATTR: u8 = 0;
pub const MJ_SRC_ELEM0: u8 = 3;
pub const MJ_SRC_KDIM: u8 = 2;
pub const MJ_SRC_LDIM: u8 = 1;
pub use sift_pg_agg_plan::plan::abi::unnest::NOT_EXPR;
pub const PQ_AND: u32 = 1;
pub const PQ_PRED: u32 = 0;
pub const PREAGG_QUAL_MAX_LEAVES: c_int = 32;
pub use sift_pg_agg_plan::plan::abi::unnest::SAGG_JX_RAISES;
pub use sift_pg_base::abi::consts::{SAGG_J_SEMI_EQUI, SAGG_SRC_DIM, SAGG_SRC_ELEM};
pub use sift_pg_f2_storage::consts::SAGG_JX_VALUE;
pub const SAGG_STAGE_UNCAST_WHERE: u8 = 0;
pub const SAGG_STAGE_WHERE: u8 = 1;
pub use sift_pg_f2_storage::consts::SEC_ZONES;
pub const SIFT_AGG_CARD_PARTS: usize = 16;
pub use sift_pg_base::abi::consts::{SIFT_AGG_ELEM_VATT, SIFT_AGG_JVIRT_SPAN, SIFT_AGG_JVIRT_VATT};
pub use sift_pg_f2_storage::consts::SIFT_AGG_JOINED_DIM;
pub const F2_MAX_SCAN_BOUNDS: usize = 8;
pub use sift_pg_base::abi::consts::SIFT_AGG_MAX_COLS;
pub use sift_pg_f2_scope::shared::F2_XELEM_COLS as SIFT_AGG_XELEM_COLS;
pub use sift_pg_f2_storage::consts::SIFT_AM_PREAGG;
pub const ARRAY_END: i32 = 0;
pub const CARD_HIST_BUCKETS: usize = 16;
pub const SIFT_CARD_MAX_PREDS: usize = 32;
pub use sift_pg_agg_plan::plan::unnest::plan::SIFT_COL_ARRLEN_LANES;
pub use sift_pg_base::abi::consts::{SIFT_CD_ATT_TID_REMAP, SIFT_COL_MAX_LANES};
pub use sift_pg_f2_storage::consts::SIFT_COL_SYNOPSIS_MAX_COLS;
pub const SIFT_CSTAT_HAS_HIST: u16 = 1 << 3;
pub const SIFT_CSTAT_HAS_MCV: u16 = 1 << 4;
pub use sift_pg_base::abi::consts::SIFT_CSTAT_HAS_NDV;
pub const SIFT_CSTAT_HIST_REST: u16 = 1 << 10;
pub const SIFT_CSYN_ALL_PARTS: u16 = 1 << 0;
pub use sift_pg_f2_storage::consts::{SIFT_DATEBIN_DAY, SIFT_DATEBIN_MONTH};
pub const SIFT_DATEBIN_QUARTER: i64 = -3;
pub const SIFT_DATEBIN_WEEK: i64 = -2;
pub const SIFT_DATEBIN_YEAR: i64 = -4;
pub use sift_pg_f2_storage::consts::{
    SIFT_DERIVED_LEAF_BASE, SIFT_DERIVED_READY, SIFT_DICT_KIND_STR, SIFT_GVIS_PER_ROW,
    SIFT_MEM_MAX_BLOCK, SIFT_PAG_NBINS, SIFT_PAR_PART_L0_SLAB,
};
pub const SIFT_PDIM_DATE_MONTH: u8 = 13;
pub use sift_pg_f2_storage::consts::{SIFT_PDIM_DATE_YEAR, SIFT_PDIM_MONTH, SIFT_PDIM_TS_DAY};
pub const SIFT_PDIM_TS_MONTH: u8 = 6;
pub use sift_pg_f2_storage::consts::SIFT_PDIST_EMPTY;
pub const SIFT_PDIST_I64_COUNTED: u8 = 10;
pub const SIFT_PDIST_I64_DELTA: u8 = 5;
pub const SIFT_PDIST_I64_DELTA_C: u8 = 9;
pub const SIFT_PDIST_I64_FIXED: u8 = 6;
pub const SIFT_PDIST_I64_LIST: u8 = 3;
pub const SIFT_PDIST_INLINE_I64: u8 = 7;
pub use sift_pg_f2_storage::consts::{SIFT_PDIST_MODE_MASK, SIFT_PDIST_OVERFLOW};
pub const SIFT_PDIST_U32_LIST: u8 = 2;
pub use sift_pg_f2_storage::consts::{SIFT_PMEAS_F8, SIFT_PMEAS_INT64, SIFT_PMEAS_NUM64};
pub const SIFT_PPRED_UNRESOLVED: u8 = 0;
pub use sift_pg_f2_storage::consts::{
    SIFT_PREAGG_DEAD_MAX, SIFT_PREAGG_MAX_DIST, SIFT_PREAGG_VQUAL_MAX_SPANS,
};
pub const SIFT_PSCOPE_NONE: u32 = 0;
pub use sift_pg_base::abi::consts::{SIFT_STAR_MAX_DIMS, SPK_STR, SSC_F64, SSC_STR, SVD_PG_EXPR};
pub use sift_pg_f2_storage::consts::{
    SIFT_PSYN_HAS_CUBE_STATS, SIFT_PSYN_HAS_FAMILY_META, SIFT_SERVE_DELTA_CUBE, SPO_EQ,
};
