#![forbid(unsafe_code)]

//! Format-agnostic `sift_col` Index Access Method router, shared reloptions,
//! predicate compilation, relcache/IOS metadata, and cross-format connection /
//! SQL dispatch (`src/col/am/`).

pub mod agg_heavy;
pub mod am_orch;
pub mod bounds_eval;
pub mod cluster;
pub mod col_names_orch;
pub mod dictcache;
pub mod dispatch;
pub mod expr_eval;
pub mod expr_num;
pub mod expr_plan;
pub mod filter;
pub mod gen_sort;
pub mod gorder_chunks;
pub mod gorder_seek;
pub mod gquant_enc;
pub mod hybrid_quals;
pub mod hybrid_semi;
pub mod memtrack_telemetry;
pub mod names_text;
pub mod options;
pub mod order_latest;
pub mod osa;
pub mod pg;
pub mod preds;
pub mod qual_contains;
pub mod qual_pipeline;
pub mod range;
pub mod rel;
pub mod relopts;
pub mod route;
pub mod shape;
pub mod spec_pack;
pub mod spool;
pub mod src_fold;
pub mod tidbridge;
pub mod vexpr_eval;
pub mod zoneoff;

pub use dispatch::{
    CompareType, FormatMajor, SIFT_FORMAT1_MAJOR, SIFT_FORMAT2_MAJOR_ID, SiftColSqlFn, SqlAcl,
    translate_cmptype, translate_strategy,
};
pub use options::{
    FORMAT1_ONLY_RELOPTS, SIFT_COL_DEAD_AUTO, SIFT_DEFAULT_WRITE_BUFFER_LIMIT,
    SIFT_F2_KLL_MAX_COLS, SIFT_KLL_K_MAX, SIFT_SUPER_DEFAULT_FAN, SIFT_SUPER_MAX_FAN,
    SIFT_SUPER_MIN_FAN, SiftColOptions, parse_compression_policy,
};
pub use preds::{
    BT_EQ_STRATEGY, BT_GE_STRATEGY, BT_GT_STRATEGY, BT_LE_STRATEGY, BT_LT_STRATEGY, COL_STRAT_LIKE,
    COL_STRAT_NE, COL_STRAT_NET_FIRST, COL_STRAT_NET_LAST, COL_STRAT_NOT_LIKE,
    COL_STRAT_RANGE_FIRST, COL_STRAT_RANGE_LAST, COL_STRAT_STARTS_WITH, DATEVAL_NOBEGIN,
    DATEVAL_NOEND, SIFT_LIKE_INFIX_MIN, SK_ISNULL, SK_SEARCHARRAY, SK_SEARCHNOTNULL, SK_SEARCHNULL,
    USECS_PER_DAY, is_int_pair, is_xtime_pair, like_escape,
};
pub use rel::{BuildHeapLock, plan_build_heap_lock};
pub use route::{
    JrnlCoverInfo, ParentIndexCandidate, jrnl_covers_rows, parse_repack_index_oid,
    scope_journal_read_stamp, select_serving_index, xid_precedes,
};
