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
pub mod route;
pub mod shape;
pub mod spec_pack;
pub mod spool;
pub mod src_fold;
pub mod tidbridge_ops;
pub mod vexpr_ext_ops;
pub mod zoneoff;

pub use dispatch::{
    AmCapabilities, BuildRoutingContext, ColAmRouter, ColFormatOps, CompareType, CostEstimate,
    CostRequest, FormatMajor, IndexBuildStats, IndexFormatSource, IndexTarget, SIFT_FORMAT1_MAJOR,
    SIFT_FORMAT2_MAJOR_ID, ScanHandle, SiftColSqlFn, SqlAcl, VacuumStats, format1_only,
    offers_order, translate_cmptype, translate_strategy,
};
pub use options::{
    ColTriState, CompressionAlgo, CompressionPolicy, FORMAT1_ONLY_RELOPTS, KeyOrderExpanded,
    OptionNotice, PreaggCubeArm, PreaggSpec, SIFT_COL_DEAD_AUTO, SIFT_DEFAULT_WRITE_BUFFER_LIMIT,
    SIFT_F2_KLL_MAX_COLS, SIFT_KLL_K_DEFAULT, SIFT_KLL_K_MAX, SIFT_KLL_K_MIN,
    SIFT_MAX_WRITE_BUFFER_LIMIT, SIFT_MIN_WRITE_BUFFER_LIMIT, SIFT_SUPER_DEFAULT_FAN,
    SIFT_SUPER_MAX_FAN, SIFT_SUPER_MIN_FAN, ScopeDecl, SiftColOptions, SketchSpec, SkipIndexItem,
    SkipIndexKind, TimeSliceSpec, TimeSliceUnit, expand_key_order, parse_col_options,
    parse_compression_policy, parse_preagg_option, parse_scope_option, parse_sketches_option,
    parse_skip_index_option, parse_time_slice_option, validate_return_columns_syntax,
    warn_f2_deprecated_relopts,
};
pub use preds::{
    BT_EQ_STRATEGY, BT_GE_STRATEGY, BT_GT_STRATEGY, BT_LE_STRATEGY, BT_LT_STRATEGY,
    COL_STRAT_ARR_CONTAINS, COL_STRAT_IEQ, COL_STRAT_ILIKE, COL_STRAT_LIKE, COL_STRAT_NE,
    COL_STRAT_NET_FIRST, COL_STRAT_NET_LAST, COL_STRAT_NOT_LIKE, COL_STRAT_RANGE_FIRST,
    COL_STRAT_RANGE_LAST, COL_STRAT_STARTS_WITH, ColKeysContext, CompiledPreds, DATEVAL_NOBEGIN,
    DATEVAL_NOEND, LikeShape, PlannerClauseIr, SIFT_LIKE_INFIX_MIN, SK_ISNULL, SK_SEARCHARRAY,
    SK_SEARCHNOTNULL, SK_SEARCHNULL, ScanArg, ScanKeyIr, USECS_PER_DAY, XTimeOutcome,
    classify_like, compile_clauses, compile_scan_keys, is_int_pair, is_xtime_pair, like_escape,
    like_longest_run, like_prefix, shape_op, strategy_to_col_op, translate_xtime_bound,
};
pub use rel::{
    BuildHeapLock, IndexAttrDesc, IossHandoff, IossWant, PlanRelCache, PresentLayout, SiftColRel,
    format_key_order, order_parent_prelocks, plan_build_heap_lock, same_leaves_across_rename,
};
pub use route::{
    ChainRootMemo, ConnParentRef, ParentIndexCandidate, ResolvedParentConn, SqlDispatchDecision,
    SqlRelKind, SqlTargetInfo, TrackCacheEntry, TrackDispatchTarget, TrackEventKind,
    TrackTriggerCache, jrnl_covers_rows, parse_repack_index_oid, plan_sql_dispatch,
    scope_journal_read_stamp, select_serving_index, validate_connection_parents, xid_precedes,
};
