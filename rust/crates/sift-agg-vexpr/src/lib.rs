#![forbid(unsafe_code)]
//! Vectorized 3VL register expression VM, calendar kernels, exact numeric
//! affine expressions, string/COALESCE fast paths, `ValCache`, and zero-copy
//! read-only `JsonbSlice<'a>` (`sift-agg-vexpr`).
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`) with zero `f32::mul_add` /
//! `f64::mul_add` and exact PostgreSQL row-major raising-order parity.

pub mod agg_root;
pub mod approx_ops;
pub mod arith;
pub mod ast_host;
pub mod cal;
pub mod coalesce;
pub mod col_scan_ops;
pub mod compile;
pub mod datebin;
pub mod datum_ops;
pub mod dim_cache_keyed;
pub mod dim_cache_ops;
pub mod exec_ops;
pub mod exists_raise_ops;
pub mod explain;
pub mod ext_ops;
pub mod fail;
pub mod gpu_ops;
pub mod group_ops;
pub mod ir;
pub mod jsonb_check_ops;
pub mod jsonb_exact_ops;
pub mod jsonb_order_ops;
pub mod jsonb_slice;
pub mod late_gates;
pub mod lateral_keys_ops;
pub mod lateral_memo_ops;
pub mod num_affine;
pub mod num_expr;
pub mod pipe_ops;
pub mod str_ops;
pub mod stream_ops;
pub mod val_cache;
pub mod vexpr_plan;
pub mod vm;
mod vm_ops;

pub use arith::{
    arith_f32, arith_f64, arith_i16, arith_i32, arith_i64, arith_i128, pow10_i64, pow10_i128,
};
pub use cal::{
    DATE_NEG_INF, DATE_POS_INF, DATE_TS_END, DATE_TS_FIRST, END_TS_US, ExtractOutput, MIN_TS_US,
    PG_EPOCH_UNIX_S, PG_EPOCH_UNIX_US, TS_NEG_INF, TS_POS_INF, USECS_PER_DAY, USECS_PER_HOUR,
    USECS_PER_MINUTE, USECS_PER_SECOND, VxField, VxUnit, ZoneOff, ZonePiece, civil_from_days,
    days_from_civil, is_special_date, is_special_ts, is_valid_timestamp, vcal_date_to_ts,
    vcal_date_trunc, vcal_extract_date, vcal_extract_ts,
};
pub use coalesce::{CoalesceArg, eval_coalesce};
pub use compile::compile_vexpr;
pub use fail::{FailTracker, PgHostErr, VexprBatchError, VexprErrKind};
pub use ir::{
    StrUnaryOp, VEXPR_MAX_ARGS, VEXPR_MAX_MASKS, VEXPR_MAX_OPS, VEXPR_MAX_REGS, VecImm, VecOp,
    VecOpCode, VexprNode, VexprProg, VopFlags,
};
pub use jsonb_slice::{
    JsonbPathStep, JsonbSlice, JsonbType, NoopPgExprHost, PgExprHost, PgJsonNullCastMode,
    cast_value_to_f64, cast_value_to_i64, cmp_jsonb_containers, cmp_jsonb_values, cmp_pg_numeric,
    extract_value_text,
};
pub use num_expr::{
    AffineFactor, NUM_EXPR_MAX_FACTORS, NUM_EXPR_MAX_SCALE, NumExprSpec, eval_num_expr,
};
pub use str_ops::{
    derive_case_str, derive_strlen, derive_url_host, fold_ascii_lower, fold_ascii_upper, pg_substr,
    str_lower, str_upper, url_host, utf8_char_len,
};
pub use val_cache::{
    VAL_CACHE_INIT_CAP, VAL_CACHE_MAX_BYTES, VAL_CACHE_MAX_CAP, VAL_CACHE_MAX_ENTRIES,
    VAL_CACHE_MAX_KEY_LEN, VAL_CACHE_PROBE_THRESHOLD, ValCache, ValCacheStats,
};
pub use vm::{VMask, VexprCtx, VexprIn, VexprMaskIn, VexprOut};
