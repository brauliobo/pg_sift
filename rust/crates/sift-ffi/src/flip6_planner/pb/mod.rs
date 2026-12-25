//! Unified PG host leaf bridge for the demolished `src/host_pg/plan_bridge*.c`
//! files (`plan_bridge_pg.c` + `plan_bridge_pg_ext.c`).
//!
//! All PG-throwing leaf operations run through a single `SIFT_HOST_TRY` boundary
//! (`sift_pb_leaf_op`), and non-throwing PG struct/GUC queries run through
//! `sift_pb_leaf_query`. Every C-to-Rust throwing entrypoint enters via
//! `SIFT_RS_CALL(..., sift_rs_pb_call(...))` so zero `siglongjmp` ever crosses
//! a Rust stack frame.

pub(crate) mod card;
pub(crate) mod card_groups;
pub(crate) mod card_prune;
pub(crate) mod core_bridge;
pub(crate) mod cost;
pub(crate) mod cost_scan;
pub(crate) mod cost_share;
pub(crate) mod cte;
pub(crate) mod cte_alt;
pub(crate) mod cte_inline;
pub(crate) mod fuse;
pub(crate) mod gsets;
pub(crate) mod join_star;
pub(crate) mod join_star_ext;
pub(crate) mod leaf_helpers;
pub(crate) mod misc;
pub(crate) use leaf_helpers::{
    is_widening_int_cast, pb_list_append_int, pb_list_append_oid, pb_list_append_unique_oid,
    pb_op_run, pb_op1, pb_op2, pb_op3, pb_q_i0, pb_q_sub, pb_q0, pb_q1, pb_slice_mut, pb_slice_ro,
    set_b, set_f, set_i, set_p, set_u,
};
pub(crate) mod misc_plan;
pub(crate) mod price;
pub(crate) mod price_bytes;
pub(crate) mod qual_fuse;
pub(crate) mod range;
pub(crate) mod range_win;
pub(crate) mod read;
pub(crate) mod read_plan;
pub(crate) mod refuse;
pub(crate) mod refuse_why;
pub(crate) mod rules;
pub(crate) mod rules_cte;
pub(crate) mod scope;
pub(crate) mod scope_ext;

use core::ffi::{CStr, c_char, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::ffi_guard;
use crate::guard::host_try;

/// Unified argument carrier for `sift_pb_leaf_op`, `sift_pb_leaf_query`, and
/// `sift_rs_pb_call` (`src/host_pg/plan_bridge_pg.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPbLeafArgs {
    pub p: [*mut c_void; 8],
    pub u: [u64; 8],
    pub i: [i64; 4],
    pub d: [f64; 6],
}

impl Default for SiftPbLeafArgs {
    #[inline]
    fn default() -> Self {
        Self {
            p: [ptr::null_mut(); 8],
            u: [0; 8],
            i: [0; 4],
            d: [0.0; 6],
        }
    }
}

unsafe extern "C" {
    pub(crate) fn sift_pb_leaf_op(
        op: u32,
        a: *mut SiftPbLeafArgs,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_pb_leaf_query(op: u32, a: *mut SiftPbLeafArgs) -> u64;
}

// ============================================================================
// Leaf Query Op Codes (`PBQ_*`) — non-throwing PG struct / GUC / List / BMS
// ============================================================================

pub(crate) const PBQ_NODE_TAG: u32 = 1;
pub(crate) const PBQ_LIST_LEN: u32 = 2;
pub(crate) const PBQ_LIST_NTH: u32 = 3;
pub(crate) const PBQ_LIST_NTH_INT: u32 = 4;
pub(crate) const PBQ_LIST_NTH_OID: u32 = 5;
pub(crate) const PBQ_LIST_SET_NTH: u32 = 6;
pub(crate) const PBQ_LIST_MEM_PTR: u32 = 7;
pub(crate) const PBQ_LIST_MEM_INT: u32 = 8;
pub(crate) const PBQ_LIST_MEM_OID: u32 = 9;
pub(crate) const PBQ_BMS_INFO: u32 = 10;
pub(crate) const PBQ_BMS_NEXT: u32 = 11;
pub(crate) const PBQ_BMS_MEMBER: u32 = 12;
pub(crate) const PBQ_BMS_REL: u32 = 13;
pub(crate) const PBQ_GUC_SNAPSHOT: u32 = 14;
pub(crate) const PBQ_GUC_FLAGS: u32 = 15;
pub(crate) const PBQ_GUC_COSTS: u32 = 16;
pub(crate) const PBQ_SET_GLOBAL_BOOL: u32 = 18;
pub(crate) const PBQ_LIMIT_VAL: u32 = 19;
pub(crate) const PBQ_CATALOG_OIDS: u32 = 20;
pub(crate) const PBQ_PLANNER_INFO: u32 = 21;
pub(crate) const PBQ_PLANNER_RT: u32 = 22;
pub(crate) const PBQ_PLANNER_REL: u32 = 23;
pub(crate) const PBQ_QUERY_INFO: u32 = 24;
pub(crate) const PBQ_QUERY_LISTS: u32 = 25;
pub(crate) const PBQ_REL_INFO: u32 = 26;
pub(crate) const PBQ_REL_LISTS: u32 = 27;
pub(crate) const PBQ_RTE_INFO: u32 = 28;
pub(crate) const PBQ_INDEX_INFO: u32 = 29;
pub(crate) const PBQ_RESTRICT_INFO: u32 = 30;
pub(crate) const PBQ_VAR_INFO: u32 = 31;
pub(crate) const PBQ_CONST_INFO: u32 = 32;
pub(crate) const PBQ_OP_FUNC_INFO: u32 = 33;
pub(crate) const PBQ_AGGREF_INFO: u32 = 34;
pub(crate) const PBQ_AGGREF_SET_LOC: u32 = 35;
pub(crate) const PBQ_SUBSCR_INFO: u32 = 36;
pub(crate) const PBQ_TLE_INFO: u32 = 37;
pub(crate) const PBQ_SGC_INFO: u32 = 38;
pub(crate) const PBQ_PATH_INFO: u32 = 39;
pub(crate) const PBQ_PATH_EXTRA: u32 = 40;
pub(crate) const PBQ_PLAN_INFO: u32 = 41;
pub(crate) const PBQ_PLAN_EXTRA: u32 = 42;
pub(crate) const PBQ_PSTMT_INFO: u32 = 43;
pub(crate) const PBQ_MISC_NODE_INFO: u32 = 44;
pub(crate) const PBQ_REL_META: u32 = 45;
pub(crate) const PBQ_SIFT_ID_CHECK: u32 = 48;
pub(crate) const PBQ_PLAN_COUNT: u32 = 50;
pub(crate) const PBQ_MEMO_SLOT_INFO: u32 = 51;
pub(crate) const PBQ_AGGPLAN_INFO: u32 = 52;
pub(crate) const PBQ_SPEC_INFO: u32 = 53;
pub(crate) const PBQ_SPEC_WRITE: u32 = 54;
pub(crate) const PBQ_REFUSE_CAND_INFO: u32 = 55;
pub(crate) const PBQ_WHY_DESC_NATTS: u32 = 56;
pub(crate) const PBQ_TEXT_QUAL_INFO: u32 = 57;
pub(crate) const PBQ_AGG_CALL_INFO: u32 = 60;
pub(crate) const PBQ_MEM_CONTEXT_INFO: u32 = 61;
pub(crate) const PBQ_NODE_SET_PTR: u32 = 62;
pub(crate) const PBQ_RTE_IS_GROUP: u32 = 63;

// ============================================================================
// Throwing Leaf Op Codes (`PBO_*`) — single `SIFT_HOST_TRY` boundary
// ============================================================================

pub(crate) const PBO_MEM: u32 = 1;
pub(crate) const PBO_LIST: u32 = 2;
pub(crate) const PBO_BMS: u32 = 3;
pub(crate) const PBO_PRED: u32 = 4;
pub(crate) const PBO_EXPR_EXTRACT: u32 = 5;
pub(crate) const PBO_EXPR_BUILD: u32 = 6;
pub(crate) const PBO_WALK_MUT: u32 = 7;
pub(crate) const PBO_STR: u32 = 8;
pub(crate) const PBO_CHECK_INT: u32 = 9;
pub(crate) const PBO_EREPORT: u32 = 10;

pub(crate) const PBO_CAT_STR: u32 = 1001;
pub(crate) const PBO_CAT_OID: u32 = 1002;
pub(crate) const PBO_SYSCACHE: u32 = 1003;
pub(crate) const PBO_SELECTIVITY: u32 = 1004;
pub(crate) const PBO_STATS: u32 = 1005;
pub(crate) const PBO_REL_OPEN_CLOSE: u32 = 1006;
pub(crate) const PBO_DATUM_OP: u32 = 1007;
pub(crate) const PBO_PLAN_RUN: u32 = 1008;
pub(crate) const PBO_REFUSE_PG: u32 = 1009;
pub(crate) const PBO_SCOPE_MEMO_PG: u32 = 1010;
pub(crate) const PBO_HYBRID_PAR: u32 = 1011;
pub(crate) const PBO_SIFT_PLAN_CALL: u32 = 1012;
pub(crate) const PBO_REWRITE_PASS: u32 = 1013;
pub(crate) const PBO_WIN_PG_OP: u32 = 1014;
pub(crate) const PBO_DATE_SHIFT_EXT: u32 = 1015;
pub(crate) const PBO_SHARED_REDUCE_EXT: u32 = 1016;
pub(crate) const PBO_FREG_OWN: u32 = 1017;
pub(crate) const PBO_CARD_ENSURE_COL: u32 = 1018;
pub(crate) const PBO_REFUSE_INIT_PG: u32 = 1019;
pub(crate) const PBO_PLAN_QUAL_SEL: u32 = 1020;
pub(crate) const PBO_CTE_PG: u32 = 1021;
pub(crate) const PBO_GSETS_PG: u32 = 1022;
pub(crate) const PBO_JOIN_STAR_PG: u32 = 1023;
pub(crate) const PBO_QUAL_FUSE_PG: u32 = 1024;
pub(crate) const PBO_RANGE_PG: u32 = 1025;
pub(crate) const PBO_RANGE_WIN_PG: u32 = 1026;
pub(crate) const PBO_SCOPE_PG: u32 = 1027;

// ============================================================================
// C -> Rust Entrypoint Call Codes (`PB_CALL_*`)
// ============================================================================

// core_bridge (100..199)
pub(crate) const PB_CALL_CARD_ESTIMATE: u32 = 100;
pub(crate) const PB_CALL_FREG_CREATE: u32 = 101;
pub(crate) const PB_CALL_PLAN_QUERY_OK: u32 = 102;
pub(crate) const PB_CALL_PLAN_FACT_OK: u32 = 103;
pub(crate) const PB_CALL_PLAN_BASE_RELIDS: u32 = 104;
pub(crate) const PB_CALL_PLAN_SHAPE: u32 = 105;
pub(crate) const PB_CALL_GROUP_EXPRS_OF: u32 = 106;
pub(crate) const PB_CALL_SCOPE_PARSE: u32 = 107;
pub(crate) const PB_CALL_SCOPE_SPECS: u32 = 108;
pub(crate) const PB_CALL_SCOPE_LEGS: u32 = 109;

// refuse (200..299)
pub(crate) const PB_CALL_EXPLAIN_BEGIN: u32 = 200;
pub(crate) const PB_CALL_REFUSALS_BEGIN: u32 = 201;
pub(crate) const PB_CALL_EXPLAIN_PLANNED: u32 = 202;
pub(crate) const PB_CALL_EXPLAIN_TAKE: u32 = 203;
pub(crate) const PB_CALL_AGG_REFUSE: u32 = 204;
pub(crate) const PB_CALL_ARM_CAND_PRICED: u32 = 205;
pub(crate) const PB_CALL_ARM_CAND_REFUSED: u32 = 206;
pub(crate) const PB_CALL_ARM_PRICED_SPILL: u32 = 207;
pub(crate) const PB_CALL_ARM_PRICED: u32 = 208;
pub(crate) const PB_CALL_ARM_USED: u32 = 209;
pub(crate) const PB_CALL_ARM_REFUSED_BY: u32 = 210;
pub(crate) const PB_CALL_ARM_REFUSED_ROWS: u32 = 211;
pub(crate) const PB_CALL_ARM_REFUSED_BY_SHAPE: u32 = 212;
pub(crate) const PB_CALL_ARM_REFUSED_CAT: u32 = 213;
pub(crate) const PB_CALL_ARMS_SAVE: u32 = 214;
pub(crate) const PB_CALL_ARMS_RESTORE: u32 = 215;
pub(crate) const PB_CALL_EXPLAIN_WHY: u32 = 216;
pub(crate) const PB_CALL_REFUSAL_SLUGS: u32 = 217;
pub(crate) const PB_CALL_REFUSE_INIT: u32 = 218;
pub(crate) const PB_CALL_NOTE_PREAGG_USED: u32 = 219;

// misc (300..399)
pub(crate) const PB_CALL_SLICE_CUTS: u32 = 300;
pub(crate) const PB_CALL_CUT_FIND: u32 = 301;
pub(crate) const PB_CALL_CUT_DESC: u32 = 302;
pub(crate) const PB_CALL_HYBRID_PAR_SHAPE_OK: u32 = 303;
pub(crate) const PB_CALL_HYBRID_PAR_CAN_PAR: u32 = 304;
pub(crate) const PB_CALL_HYBRID_PAR_ADD_PARTIAL: u32 = 305;
pub(crate) const PB_CALL_TEXT_QUAL_OF: u32 = 306;
pub(crate) const PB_CALL_SCOPE_MEMO_PUBLISH: u32 = 307;
pub(crate) const PB_CALL_SCOPE_MEMO_OLDEST: u32 = 308;
pub(crate) const PB_CALL_SCOPE_MEMO_EVICT: u32 = 309;
pub(crate) const PB_CALL_SCOPE_MEMO_REGISTER: u32 = 310;
pub(crate) const PB_CALL_MAKE_DATE_PLI: u32 = 311;
pub(crate) const PB_CALL_UNION_DAY_SHIFTS: u32 = 312;
pub(crate) const PB_CALL_PLACE_DATE_SHIFT_KEY: u32 = 313;
pub(crate) const PB_CALL_CTE_WINDOW_SUBQ_PROPS: u32 = 314;

// rules (400..499)
pub(crate) const PB_CALL_NOTE_NORMAL: u32 = 400;
pub(crate) const PB_CALL_NORMAL_COST: u32 = 401;
pub(crate) const PB_CALL_ARM_PLAN_NOTE: u32 = 402;
pub(crate) const PB_CALL_TID_QUAL: u32 = 403;
pub(crate) const PB_CALL_FLOAT_FACTOR_SUM: u32 = 404;
pub(crate) const PB_CALL_AGG_KIND: u32 = 405;
pub(crate) const PB_CALL_AGG_KIND_CONST: u32 = 406;
pub(crate) const PB_CALL_AGG_KIND_TAKES: u32 = 407;
pub(crate) const PB_CALL_AGG_KIND_TAKES_COL: u32 = 408;
pub(crate) const PB_CALL_CONST_KEYS_AS_WRITTEN: u32 = 409;
pub(crate) const PB_CALL_CONST_GROUPING_OK: u32 = 410;
pub(crate) const PB_CALL_CONST_KEY_GROUPINGS: u32 = 411;
pub(crate) const PB_CALL_CONST_KEYS_OUTPUT: u32 = 412;
pub(crate) const PB_CALL_PT_LIST_DISPATCH: u32 = 413;
pub(crate) const PB_CALL_SHARED_FLATTEN_VARS: u32 = 414;

// card (500..599)
pub(crate) const PB_CALL_CONST_ARRAY_LEN: u32 = 500;
pub(crate) const PB_CALL_CARD_QUERY: u32 = 501;
pub(crate) const PB_CALL_CARD_REL: u32 = 502;
pub(crate) const PB_CALL_CARD_GROUPS: u32 = 503;
pub(crate) const PB_CALL_REL_PATHS: u32 = 504;

// cost (600..699)
pub(crate) const PB_CALL_GROUP_SPILL_COST: u32 = 600;
pub(crate) const PB_CALL_LOOKUP_KEYS_GUESS: u32 = 601;
pub(crate) const PB_CALL_LOOKUPS_GUESS: u32 = 602;
pub(crate) const PB_CALL_CTE_ROOT: u32 = 603;
pub(crate) const PB_CALL_BASE_LEAD_ATT: u32 = 604;
pub(crate) const PB_CALL_JOIN_KEY_SHARE: u32 = 605;
pub(crate) const PB_CALL_OFF_KEY_SEL: u32 = 606;
pub(crate) const PB_CALL_STAT_INT_SPAN: u32 = 607;
pub(crate) const PB_CALL_CARD_LEAF: u32 = 608;
pub(crate) const PB_CALL_CARD_GROUP_EST: u32 = 609;
pub(crate) const PB_CALL_SPEC_NCOLS_READ: u32 = 610;
pub(crate) const PB_CALL_QUALS_SEL: u32 = 611;
pub(crate) const PB_CALL_AGGS_ROW_COST: u32 = 612;
pub(crate) const PB_CALL_DISTINCT_SORT_COST: u32 = 613;
pub(crate) const PB_CALL_OPEN_COST: u32 = 614;
pub(crate) const PB_CALL_TWO_SHARED_SAVINGS: u32 = 615;
pub(crate) const PB_CALL_TWO_DIM_COST: u32 = 616;

// price (700..799)
pub(crate) const PB_CALL_VAR_CLUSTERED: u32 = 700;
pub(crate) const PB_CALL_KEY_SKEW: u32 = 701;
pub(crate) const PB_CALL_KEY_TOP_EXCESS: u32 = 702;
pub(crate) const PB_CALL_SETS_GROUPS: u32 = 703;
pub(crate) const PB_CALL_REPORTED_GROUPS: u32 = 704;
pub(crate) const PB_CALL_CLAUSE_PRUNE: u32 = 705;
pub(crate) const PB_CALL_TABLE_PRUNE: u32 = 706;
pub(crate) const PB_CALL_LEAD_HEAP_ATT: u32 = 707;
pub(crate) const PB_CALL_INDEX_PRUNE: u32 = 708;
pub(crate) const PB_CALL_PARTS_OPEN_COST: u32 = 709;
pub(crate) const PB_CALL_INDEX_PARTS: u32 = 710;
pub(crate) const PB_CALL_IN_LISTS_COST: u32 = 711;
pub(crate) const PB_CALL_AGG_PRICE: u32 = 712;
pub(crate) const PB_CALL_AGG_COST: u32 = 713;
pub(crate) const PB_CALL_SCAN_PRICE: u32 = 714;

// read (800..899)
pub(crate) const PB_CALL_REL_READ_COST: u32 = 800;
pub(crate) const PB_CALL_NATIVE_READ_COST: u32 = 801;
pub(crate) const PB_CALL_PROBE_RUN_COST: u32 = 802;
pub(crate) const PB_CALL_DIM_COST: u32 = 803;
pub(crate) const PB_CALL_READ_COST: u32 = 804;
pub(crate) const PB_CALL_SCOPE_JOIN_COST: u32 = 805;

// cte (900..999)
pub(crate) const PB_CALL_CTE_RUNS_AGG_SCAN: u32 = 900;
pub(crate) const PB_CALL_CTE_PLAN_QUERY: u32 = 901;
pub(crate) const PB_CALL_CTE_PLAN_PLAIN_IN: u32 = 902;
pub(crate) const PB_CALL_CTE_PREPARE_VARIANT: u32 = 903;
pub(crate) const PB_CALL_CTE_PLAN_CTE_ALT: u32 = 904;
pub(crate) const PB_CALL_CTE_PLAN_DIM_ALT: u32 = 905;
pub(crate) const PB_CALL_CTE_PLAN_LATERAL_ALT: u32 = 906;
pub(crate) const PB_CALL_CTE_PLAN_UNION_ALT: u32 = 907;
pub(crate) const PB_CALL_CTE_RESOLVE_VALUES: u32 = 908;

// gsets (1000..1099)
pub(crate) const PB_CALL_GSET_HAVING_SAFE: u32 = 1000;
pub(crate) const PB_CALL_GSET_STRIP_ARITH: u32 = 1001;
pub(crate) const PB_CALL_INDEX_ADVICE: u32 = 1002;
pub(crate) const PB_CALL_SCOPE_INDEX_ADVICE: u32 = 1003;
pub(crate) const PB_CALL_SCORE_COL: u32 = 1004;
pub(crate) const PB_CALL_READS_OTHER_SCORE: u32 = 1005;
pub(crate) const PB_CALL_SOURCE_GROUP_PATH: u32 = 1006;
pub(crate) const PB_CALL_COMPILE_AGGREGATE: u32 = 1007;
pub(crate) const PB_CALL_TEXT_QUAL: u32 = 1008;
pub(crate) const PB_CALL_COMPILE_TEXT: u32 = 1009;

// join_star (1100..1199)
pub(crate) const PB_CALL_STAR_FIT_RAW_PUSH: u32 = 1100;
pub(crate) const PB_CALL_STAR_FIT_PUSH: u32 = 1101;
pub(crate) const PB_CALL_STAR_SCAN_KEYS: u32 = 1102;
pub(crate) const PB_CALL_SERIES_RTE: u32 = 1103;
pub(crate) const PB_CALL_SERIES_SEED: u32 = 1104;
pub(crate) const PB_CALL_SERIES_COLUMN: u32 = 1105;
pub(crate) const PB_CALL_SERIES_QUALS: u32 = 1106;
pub(crate) const PB_CALL_SEMI_PATHS: u32 = 1107;
pub(crate) const PB_CALL_JOIN_REL_RAISES: u32 = 1108;
pub(crate) const PB_CALL_JOIN_ECLASSES_RAISE: u32 = 1109;
pub(crate) const PB_CALL_JOIN_DIM_QUALS_RAISE: u32 = 1110;
pub(crate) const PB_CALL_JOIN_PATH_READ_FIRST: u32 = 1111;
pub(crate) const PB_CALL_JOIN_DIM_ALWAYS_READ: u32 = 1112;
pub(crate) const PB_CALL_JOIN_FACT_PROBE_QUALS: u32 = 1113;
pub(crate) const PB_CALL_JOIN_DIM_RAISES: u32 = 1114;
pub(crate) const PB_CALL_JOIN_MEMOIZE_RAISE: u32 = 1115;
pub(crate) const PB_CALL_TESTS_SPLIT: u32 = 1116;
pub(crate) const PB_CALL_TESTS_CONTAINS_QUALS: u32 = 1117;
pub(crate) const PB_CALL_STAR_LAZY_RESOLVE_IOS: u32 = 1118;
pub(crate) const PB_CALL_STAR_LAZY_REWRITE_IOS: u32 = 1119;
pub(crate) const PB_CALL_STAR_LAZY_MATCH_KEYS: u32 = 1120;
pub(crate) const PB_CALL_STAR_LAZY_MATCH_CONST: u32 = 1121;
pub(crate) const PB_CALL_STAR_LAZY_SET_INDEX: u32 = 1122;

// qual_fuse (1200..1299)
pub(crate) const PB_CALL_FUSE_DESCRIBE: u32 = 1200;
pub(crate) const PB_CALL_FUSE_GATES_FIT: u32 = 1201;
pub(crate) const PB_CALL_FUSE_PREP_PASS: u32 = 1202;
pub(crate) const PB_CALL_RESOLVE_TZ: u32 = 1203;
pub(crate) const PB_CALL_UTC_ZONE: u32 = 1204;
pub(crate) const PB_CALL_CALENDAR_STEP: u32 = 1205;
pub(crate) const PB_CALL_STEP_OPEN: u32 = 1206;
pub(crate) const PB_CALL_STEP_RUNS: u32 = 1207;
pub(crate) const PB_CALL_STEP_TEXT: u32 = 1208;
pub(crate) const PB_CALL_JSON_EXC_READ: u32 = 1209;
pub(crate) const PB_CALL_JSON_EXC_RAISE: u32 = 1210;
pub(crate) const PB_CALL_JSON_FLOAT_INT: u32 = 1211;
pub(crate) const PB_CALL_JSON_FLOAT_INT_RAISE: u32 = 1212;

// range (1300..1399)
pub(crate) const PB_CALL_RANGE_JOIN_PRUNE: u32 = 1300;

// range_win (1400..1499)
pub(crate) const PB_CALL_RANGE_JOIN_PERIODS: u32 = 1400;
pub(crate) const PB_CALL_WIN_FRAME: u32 = 1401;
pub(crate) const PB_CALL_WIN_ROLLING_FRAME: u32 = 1402;
pub(crate) const PB_CALL_WIN_COMPAT_ORDER: u32 = 1403;
pub(crate) const PB_CALL_WINDOW_ALLOC: u32 = 1404;
pub(crate) const PB_CALL_WIN_DATUM: u32 = 1405;
pub(crate) const PB_CALL_WIN_OPEN: u32 = 1406;
pub(crate) const PB_CALL_WIN_STEP: u32 = 1407;
pub(crate) const PB_CALL_SCOPE_SPEC_PACK: u32 = 1408;
pub(crate) const PB_CALL_SCOPE_SPEC_UNPACK: u32 = 1409;
pub(crate) const PB_CALL_SCOPE_READ_INDEXES: u32 = 1410;
pub(crate) const PB_CALL_DATEBIN_RAISE: u32 = 1411;
pub(crate) const PB_CALL_NUMAVG_DATUM: u32 = 1412;

// scope (1500..1599)
pub(crate) const PB_CALL_SCOPE_COMPILE_ROLLUP: u32 = 1500;
pub(crate) const PB_CALL_SCOPE_UNION_KEY_COL: u32 = 1501;
pub(crate) const PB_CALL_SCOPE_OPEN: u32 = 1502;
pub(crate) const PB_CALL_SCOPE_INDEX_USABLE: u32 = 1503;
pub(crate) const PB_CALL_SCOPE_CLOSE: u32 = 1504;
pub(crate) const PB_CALL_SCOPE_COUNT: u32 = 1505;
pub(crate) const PB_CALL_SCOPE_CANDIDATE: u32 = 1506;
pub(crate) const PB_CALL_SCOPE_OUT_NAN: u32 = 1507;
pub(crate) const PB_CALL_MARKER_TAKE: u32 = 1508;
pub(crate) const PB_CALL_MARKER_JOINS: u32 = 1509;
pub(crate) const PB_CALL_MARKER_PACK: u32 = 1510;
pub(crate) const PB_CALL_MARKER_UNPACK: u32 = 1511;
pub(crate) const PB_CALL_MARKER_BEGIN: u32 = 1512;
pub(crate) const PB_CALL_MARKER_EXPLAIN: u32 = 1513;

// Callback IDs (`PB_CB_*`)
pub(crate) const PB_CB_FORGET_CX: u32 = 1;
pub(crate) const PB_CB_FORGET_ARMS: u32 = 2;
pub(crate) const PB_CB_ASSIGN_NOTICE: u32 = 3;
pub(crate) const PB_CB_ASSIGN_COUNT: u32 = 4;
pub(crate) const PB_CB_NORMAL_RELS_RESET: u32 = 5;
pub(crate) const PB_CB_DATE_SHIFT_EXT: u32 = 6;
pub(crate) const PB_CB_ALL_REWRITE_EXT: u32 = 7;
pub(crate) const PB_CB_SHARED_REDUCE_EXT: u32 = 8;
pub(crate) const PB_CB_MARK_CTE: u32 = 9;
pub(crate) const PB_CB_BOUNDED_KEYS: u32 = 10;
pub(crate) const PB_CB_MAY_UNION: u32 = 11;
pub(crate) const PB_CB_SCOPE_RW: u32 = 12;

// Dense NodeTag codes mapped by `PBQ_NODE_TAG`
pub(crate) const TAG_OTHER: u64 = 0;
pub(crate) const TAG_VAR: u64 = 1;
pub(crate) const TAG_CONST: u64 = 2;
pub(crate) const TAG_PARAM: u64 = 3;
pub(crate) const TAG_OPEXPR: u64 = 4;
pub(crate) const TAG_FUNCEXPR: u64 = 5;
pub(crate) const TAG_SAOP: u64 = 6;
pub(crate) const TAG_NULLTEST: u64 = 7;
pub(crate) const TAG_BOOLEXPR: u64 = 8;
pub(crate) const TAG_BOOLTEST: u64 = 9;
pub(crate) const TAG_RELABEL: u64 = 10;
pub(crate) const TAG_AGGREF: u64 = 11;
pub(crate) const TAG_GROUPINGFUNC: u64 = 12;
pub(crate) const TAG_WINDOWFUNC: u64 = 13;
pub(crate) const TAG_SUBLINK: u64 = 14;
pub(crate) const TAG_SUBPLAN: u64 = 15;
pub(crate) const TAG_PHV: u64 = 16;
pub(crate) const TAG_SUBSCR: u64 = 17;
pub(crate) const TAG_CASEEXPR: u64 = 18;
pub(crate) const TAG_NULLIF: u64 = 19;
pub(crate) const TAG_QUERY: u64 = 20;
pub(crate) const TAG_RTE: u64 = 21;
pub(crate) const TAG_JOINEXPR: u64 = 22;
pub(crate) const TAG_FROMEXPR: u64 = 23;
pub(crate) const TAG_RINFO: u64 = 24;
pub(crate) const TAG_LIST: u64 = 25;
pub(crate) const TAG_EXECUTESTMT: u64 = 27;
pub(crate) const TAG_PROJ_PATH: u64 = 30;
pub(crate) const TAG_GATHER_PATH: u64 = 31;
pub(crate) const TAG_GATHER_MERGE_PATH: u64 = 32;
pub(crate) const TAG_CUSTOM_PATH: u64 = 33;
pub(crate) const TAG_INDEX_PATH: u64 = 34;
pub(crate) const TAG_BITMAP_HEAP_PATH: u64 = 35;
pub(crate) const TAG_LIMIT_PATH: u64 = 36;
pub(crate) const TAG_SUBQUERY_PATH: u64 = 37;
pub(crate) const TAG_SORT_PATH: u64 = 38;
pub(crate) const TAG_INCSORT_PATH: u64 = 39;
pub(crate) const TAG_MEMOIZE_PATH: u64 = 40;
pub(crate) const TAG_AGG_PATH: u64 = 41;
pub(crate) const TAG_UNIQUE_PATH: u64 = 42;
pub(crate) const TAG_NEST_PATH: u64 = 43;
pub(crate) const TAG_MERGE_PATH: u64 = 44;
pub(crate) const TAG_HASH_PATH: u64 = 45;
pub(crate) const TAG_MATERIAL_PATH: u64 = 46;
pub(crate) const TAG_CUSTOM_SCAN: u64 = 50;
pub(crate) const TAG_SUBQUERY_SCAN: u64 = 51;
pub(crate) const TAG_APPEND: u64 = 52;
pub(crate) const TAG_MERGE_APPEND: u64 = 53;
pub(crate) const TAG_BITMAP_AND: u64 = 54;
pub(crate) const TAG_BITMAP_OR: u64 = 55;
pub(crate) const TAG_INDEX_SCAN: u64 = 56;
pub(crate) const TAG_INDEX_ONLY_SCAN: u64 = 57;
pub(crate) const TAG_BITMAP_INDEX_SCAN: u64 = 58;
pub(crate) const TAG_BITMAP_HEAP_SCAN: u64 = 59;
pub(crate) const TAG_CTE_SCAN: u64 = 60;
pub(crate) const TAG_FUNCTION_SCAN: u64 = 61;
pub(crate) const TAG_NESTLOOP: u64 = 62;
pub(crate) const TAG_HASHJOIN: u64 = 63;
pub(crate) const TAG_MERGEJOIN: u64 = 64;
pub(crate) const TAG_AGG: u64 = 65;
pub(crate) const TAG_GROUP: u64 = 66;
pub(crate) const TAG_SORT: u64 = 67;
pub(crate) const TAG_INCSORT: u64 = 68;
pub(crate) const TAG_LIMIT: u64 = 69;
pub(crate) const TAG_RESULT: u64 = 70;
pub(crate) const TAG_WINDOWAGG: u64 = 71;
pub(crate) const TAG_PROJECTSET: u64 = 72;
pub(crate) const TAG_UNIQUE: u64 = 73;
pub(crate) const TAG_MATERIAL: u64 = 74;
pub(crate) const TAG_GATHER: u64 = 75;
pub(crate) const TAG_GATHER_MERGE: u64 = 76;
pub(crate) const TAG_MEMOIZE: u64 = 77;
pub(crate) const TAG_HASH: u64 = 78;
pub(crate) const TAG_SEQ_SCAN: u64 = 79;

// ============================================================================
// Typed Helper Wrappers
// ============================================================================

#[inline]
pub(crate) fn pb_op(op: u32, a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    host_try(|eb| unsafe { sift_pb_leaf_op(op, a, eb) })
}

#[inline]
pub(crate) fn pb_q(op: u32, a: &mut SiftPbLeafArgs) -> u64 {
    unsafe { sift_pb_leaf_query(op, a) }
}

#[inline]
pub(crate) fn pb_q_ptr(op: u32, p0: *const c_void) -> u64 {
    let mut a = SiftPbLeafArgs::default();
    a.p[0] = p0.cast_mut();
    pb_q(op, &mut a)
}

#[inline]
pub(crate) fn node_tag(node: *const c_void) -> u64 {
    if node.is_null() {
        TAG_OTHER
    } else {
        pb_q_ptr(PBQ_NODE_TAG, node)
    }
}

#[inline]
pub(crate) fn list_len(list: *const c_void) -> i32 {
    if list.is_null() {
        0
    } else {
        pb_q_ptr(PBQ_LIST_LEN, list) as i32
    }
}

#[inline]
pub(crate) fn list_nth(list: *const c_void, idx: i32) -> *mut c_void {
    let mut a = SiftPbLeafArgs::default();
    a.p[0] = list.cast_mut();
    a.i[0] = idx as i64;
    pb_q(PBQ_LIST_NTH, &mut a);
    a.p[0]
}

#[inline]
pub(crate) fn list_nth_int(list: *const c_void, idx: i32) -> i32 {
    let mut a = SiftPbLeafArgs::default();
    a.p[0] = list.cast_mut();
    a.i[0] = idx as i64;
    pb_q(PBQ_LIST_NTH_INT, &mut a) as i32
}

#[inline]
pub(crate) fn list_nth_oid(list: *const c_void, idx: i32) -> u32 {
    let mut a = SiftPbLeafArgs::default();
    a.p[0] = list.cast_mut();
    a.i[0] = idx as i64;
    pb_q(PBQ_LIST_NTH_OID, &mut a) as u32
}

#[inline]
pub(crate) fn list_member_ptr(list: *const c_void, ptr: *const c_void) -> bool {
    let mut a = SiftPbLeafArgs::default();
    a.p[0] = list.cast_mut();
    a.p[1] = ptr.cast_mut();
    pb_q(PBQ_LIST_MEM_PTR, &mut a) != 0
}

#[inline]
pub(crate) fn list_member_int(list: *const c_void, v: i32) -> bool {
    let mut a = SiftPbLeafArgs::default();
    a.p[0] = list.cast_mut();
    a.i[0] = v as i64;
    pb_q(PBQ_LIST_MEM_INT, &mut a) != 0
}

#[inline]
pub(crate) fn bms_next_member(bms: *const c_void, prev: i32) -> i32 {
    if bms.is_null() {
        return -2;
    }
    let mut a = SiftPbLeafArgs::default();
    a.p[0] = bms.cast_mut();
    a.i[0] = prev as i64;
    pb_q(PBQ_BMS_NEXT, &mut a) as i32
}

#[inline]
pub(crate) fn bms_is_empty(bms: *const c_void) -> bool {
    let mut a = SiftPbLeafArgs::default();
    a.p[0] = bms.cast_mut();
    a.u[0] = 0;
    pb_q(PBQ_BMS_INFO, &mut a) != 0
}

#[inline]
pub(crate) fn bms_membership(bms: *const c_void) -> u64 {
    let mut a = SiftPbLeafArgs::default();
    a.p[0] = bms.cast_mut();
    a.u[0] = 2;
    pb_q(PBQ_BMS_INFO, &mut a)
}

#[inline]
pub(crate) fn bms_is_member(x: i32, bms: *const c_void) -> bool {
    let mut a = SiftPbLeafArgs::default();
    a.p[0] = bms.cast_mut();
    a.i[0] = x as i64;
    pb_q(PBQ_BMS_MEMBER, &mut a) != 0
}

#[inline]
pub(crate) fn pg_list_op(
    sub: u64,
    p0: *mut c_void,
    p1: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = sub;
    a.p[0] = p0;
    a.p[1] = p1;
    pb_op(PBO_LIST, &mut a)?;
    Ok(a.p[0])
}

#[inline]
pub(crate) fn pg_lappend(list: *mut c_void, item: *mut c_void) -> Result<*mut c_void, SiftError> {
    pg_list_op(0, list, item)
}

#[inline]
pub(crate) fn pg_list_free(list: *mut c_void) -> Result<(), SiftError> {
    if !list.is_null() {
        let _ = pg_list_op(9, list, ptr::null_mut())?;
    }
    Ok(())
}

#[inline]
pub(crate) fn pg_list_make1(x: *mut c_void) -> Result<*mut c_void, SiftError> {
    pg_list_op(10, x, ptr::null_mut())
}

#[inline]
pub(crate) fn pg_list_make2(x: *mut c_void, y: *mut c_void) -> Result<*mut c_void, SiftError> {
    pg_list_op(11, x, y)
}

#[inline]
pub(crate) fn pg_list_make3(
    x: *mut c_void,
    y: *mut c_void,
    z: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = 12;
    a.p[0] = x;
    a.p[1] = y;
    a.p[2] = z;
    pb_op(PBO_LIST, &mut a)?;
    Ok(a.p[0])
}

#[inline]
pub(crate) fn pg_copy_object(node: *const c_void) -> Result<*mut c_void, SiftError> {
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = 10;
    a.p[0] = node.cast_mut();
    pb_op(PBO_EXPR_EXTRACT, &mut a)?;
    Ok(a.p[0])
}

#[inline]
pub(crate) fn pg_equal(x: *const c_void, y: *const c_void) -> Result<bool, SiftError> {
    pg_pred(0, x, y, 0)
}

#[inline]
pub(crate) fn pg_pred(
    sub: u64,
    p0: *const c_void,
    p1: *const c_void,
    i0: i64,
) -> Result<bool, SiftError> {
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = sub;
    a.p[0] = p0.cast_mut();
    a.p[1] = p1.cast_mut();
    a.i[0] = i0;
    pb_op(PBO_PRED, &mut a)?;
    Ok(a.u[0] != 0)
}

#[inline]
pub(crate) fn pg_pstrdup(s: &str) -> Result<*mut c_char, SiftError> {
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = 0;
    a.p[0] = s.as_ptr().cast_mut().cast();
    a.u[1] = s.len() as u64;
    pb_op(PBO_STR, &mut a)?;
    Ok(a.p[0].cast())
}

#[inline]
pub(crate) fn pg_pstrdup_c(p: *const c_char) -> Result<*mut c_char, SiftError> {
    if p.is_null() {
        return Ok(ptr::null_mut());
    }
    // SAFETY: caller passes valid NUL-terminated C string.
    let s = unsafe { CStr::from_ptr(p) }.to_str().unwrap_or("");
    pg_pstrdup(s)
}

#[inline]
pub(crate) fn pg_mcxt_switch(cx: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = 0;
    a.p[0] = cx;
    pb_op(PBO_MEM, &mut a)?;
    Ok(a.p[0])
}

#[inline]
pub(crate) fn pg_mcxt_reset(cx: *mut c_void) -> Result<(), SiftError> {
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = 1;
    a.p[0] = cx;
    pb_op(PBO_MEM, &mut a)
}

#[inline]
pub(crate) fn pg_mcxt_delete(cx: *mut c_void) -> Result<(), SiftError> {
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = 2;
    a.p[0] = cx;
    pb_op(PBO_MEM, &mut a)
}

#[inline]
pub(crate) fn pg_palloc(sz: usize, zero: bool) -> Result<*mut c_void, SiftError> {
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = if zero { 4 } else { 3 };
    a.u[1] = sz as u64;
    pb_op(PBO_MEM, &mut a)?;
    Ok(a.p[0])
}

#[inline]
pub(crate) fn pg_pfree(p: *mut c_void) -> Result<(), SiftError> {
    if p.is_null() {
        return Ok(());
    }
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = 5;
    a.p[0] = p;
    pb_op(PBO_MEM, &mut a)
}

#[inline]
pub(crate) fn pg_check_interrupts() -> Result<(), SiftError> {
    let mut a = SiftPbLeafArgs::default();
    pb_op(PBO_CHECK_INT, &mut a)
}

#[inline]
pub(crate) fn pg_cat_oid(sub: u64, u1: u64, u2: u64, u3: u64, i0: i64) -> Result<u64, SiftError> {
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = sub;
    a.u[1] = u1;
    a.u[2] = u2;
    a.u[3] = u3;
    a.i[0] = i0;
    pb_op(PBO_CAT_OID, &mut a)?;
    Ok(a.u[0])
}

#[inline]
pub(crate) fn pg_cat_str(
    sub: u64,
    u1: u64,
    i0: i64,
    p0: *const c_void,
) -> Result<*mut c_char, SiftError> {
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = sub;
    a.u[1] = u1;
    a.i[0] = i0;
    a.p[0] = p0.cast_mut();
    pb_op(PBO_CAT_STR, &mut a)?;
    Ok(a.p[0].cast())
}

#[inline]
pub(crate) unsafe fn cstr_opt<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        None
    } else {
        // SAFETY: caller guarantees `p` points to a valid NUL-terminated string.
        unsafe { CStr::from_ptr(p) }.to_str().ok()
    }
}

// ============================================================================
// Re-entrant AST Walker & Mutator Trampolines
// ============================================================================

struct WalkCtx<'a> {
    f: &'a mut dyn FnMut(*mut c_void) -> Result<bool, SiftError>,
}

struct MutCtx<'a> {
    f: &'a mut dyn FnMut(*mut c_void) -> Result<*mut c_void, SiftError>,
}

pub(crate) fn pg_expr_walk(
    node: *mut c_void,
    f: &mut dyn FnMut(*mut c_void) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    let mut ctx = WalkCtx { f };
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = 0;
    a.p[0] = node;
    a.p[1] = (&raw mut ctx).cast();
    pb_op(PBO_WALK_MUT, &mut a)?;
    Ok(a.u[0] != 0)
}

pub(crate) fn pg_query_walk(
    q: *mut c_void,
    flags: i32,
    f: &mut dyn FnMut(*mut c_void) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    let mut ctx = WalkCtx { f };
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = 1;
    a.p[0] = q;
    a.p[1] = (&raw mut ctx).cast();
    a.i[0] = flags as i64;
    pb_op(PBO_WALK_MUT, &mut a)?;
    Ok(a.u[0] != 0)
}

pub(crate) fn pg_expr_mut(
    node: *mut c_void,
    f: &mut dyn FnMut(*mut c_void) -> Result<*mut c_void, SiftError>,
) -> Result<*mut c_void, SiftError> {
    let mut ctx = MutCtx { f };
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = 2;
    a.p[0] = node;
    a.p[1] = (&raw mut ctx).cast();
    pb_op(PBO_WALK_MUT, &mut a)?;
    Ok(a.p[0])
}

/// Re-entrant walker step invoked by `pb_walk_cb` in `plan_bridge_pg.c`.
///
/// # Safety
/// `ctx` must point to a live `WalkCtx`; `stop_out` and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pb_walk_step(
    ctx: *mut c_void,
    node: *mut c_void,
    stop_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `ctx` is a live `WalkCtx` on the stack of `pg_expr_walk`/`pg_query_walk`.
        let w = unsafe { &mut *ctx.cast::<WalkCtx<'_>>() };
        let stop = (w.f)(node)?;
        // SAFETY: `stop_out` is a valid stack pointer in `pb_walk_cb`.
        unsafe { *stop_out = stop };
        Ok(())
    })
}

/// Re-entrant mutator step invoked by `pb_mut_cb` in `plan_bridge_pg.c`.
///
/// # Safety
/// `ctx` must point to a live `MutCtx`; `out` and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pb_mut_step(
    ctx: *mut c_void,
    node: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `ctx` is a live `MutCtx` on the stack of `pg_expr_mut`.
        let m = unsafe { &mut *ctx.cast::<MutCtx<'_>>() };
        let res = (m.f)(node)?;
        // SAFETY: `out` is a valid stack pointer in `pb_mut_cb`.
        unsafe { *out = res };
        Ok(())
    })
}

/// Unified C-to-Rust dispatcher invoked by `SIFT_RS_CALL` trampolines in
/// `src/host_pg/plan_bridge_pg.c`.
///
/// # Safety
/// `a` and `err` must be valid writable pointers for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pb_call(
    op: u32,
    a: *mut SiftPbLeafArgs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes a valid `SiftPbLeafArgs`.
        let args = unsafe { &mut *a };
        match op {
            100..=199 => core_bridge::dispatch(op, args),
            200..=299 => refuse::dispatch(op, args),
            300..=399 => misc_plan::dispatch(op, args),
            400..=499 => rules_cte::dispatch(op, args),
            500..=599 => card_prune::dispatch(op, args),
            600..=699 => cost_share::dispatch(op, args),
            700..=799 => price::dispatch(op, args),
            800..=899 => read_plan::dispatch(op, args),
            900..=999 => cte::dispatch(op, args),
            1000..=1099 => gsets::dispatch(op, args),
            1100..=1199 => join_star::dispatch(op, args),
            1200..=1299 => qual_fuse::dispatch(op, args),
            1300..=1399 => range::dispatch(op, args),
            1400..=1499 => range_win::dispatch(op, args),
            1500..=1599 => scope::dispatch(op, args),
            _ => Err(SiftError::InvalidParam {
                msg: format!("unknown pb call op {op}"),
            }),
        }
    })
}

/// Callback dispatcher invoked from static C callbacks in `plan_bridge_pg.c`.
///
/// # Safety
/// `a` and `err` must be valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pb_cb(
    cb: u32,
    a: *mut SiftPbLeafArgs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes a valid `SiftPbLeafArgs`.
        let args = unsafe { &mut *a };
        match cb {
            PB_CB_FORGET_CX => {
                refuse::on_forget_cx(args.p[0]);
                Ok(())
            }
            PB_CB_FORGET_ARMS => {
                refuse::forget_arms();
                Ok(())
            }
            PB_CB_ASSIGN_NOTICE => {
                refuse::on_assign_notice(args.u[0] != 0);
                Ok(())
            }
            PB_CB_ASSIGN_COUNT => {
                refuse::on_assign_count(args.u[0] != 0);
                Ok(())
            }
            PB_CB_NORMAL_RELS_RESET => {
                rules::on_normal_rels_reset(args.p[0]);
                Ok(())
            }
            PB_CB_DATE_SHIFT_EXT => misc_plan::date_shift_ext_cb(args),
            PB_CB_ALL_REWRITE_EXT => rules_cte::all_rewrite_ext_cb(args),
            PB_CB_SHARED_REDUCE_EXT => rules_cte::shared_reduce_ext_cb(args),
            PB_CB_MARK_CTE => cte::mark_cte_cb(args.p[0], args.p[1], args.p[2], args.p[3]),
            PB_CB_BOUNDED_KEYS => qual_fuse::bounded_keys_cb(args),
            PB_CB_MAY_UNION => {
                args.u[0] = u64::from(fuse::may_union_rs(args.p[0], args.p[1])?);
                Ok(())
            }
            PB_CB_SCOPE_RW => range_win::scope_rw_ext_cb_rs(args),
            _ => Ok(()),
        }
    })
}
