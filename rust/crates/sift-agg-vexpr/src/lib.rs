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
pub mod col_scan_ops;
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
pub mod late_gates;
pub mod lateral_keys_ops;
pub mod lateral_memo_ops;
pub mod num_affine;
pub mod pipe_ops;
pub mod str_ops;
pub mod stream_ops;
pub mod val_cache;
pub mod vexpr_plan;

pub use arith::{arith_f32, arith_f64, arith_i16, arith_i32, arith_i64};
pub use cal::{
    END_TS_US, ExtractOutput, MIN_TS_US, TS_NEG_INF, TS_POS_INF, USECS_PER_DAY, USECS_PER_HOUR,
    VxField, VxUnit, ZoneOff, ZonePiece, vcal_date_to_ts, vcal_date_trunc, vcal_extract_date,
    vcal_extract_ts,
};
pub use fail::{FailTracker, VexprErrKind};
pub use ir::VecOpCode;
pub use str_ops::{url_host, utf8_char_len};
pub use val_cache::{
    VAL_CACHE_INIT_CAP, VAL_CACHE_MAX_BYTES, VAL_CACHE_MAX_CAP, VAL_CACHE_MAX_ENTRIES,
    VAL_CACHE_MAX_KEY_LEN,
};
