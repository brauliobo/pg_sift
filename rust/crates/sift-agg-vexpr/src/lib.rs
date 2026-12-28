#![forbid(unsafe_code)]
//! Vectorized 3VL register expression VM, calendar kernels, exact numeric
//! affine expressions, string/COALESCE fast paths, `ValCache`, and zero-copy
//! read-only `JsonbSlice<'a>` (`sift-agg-vexpr`).
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`) with zero `f32::mul_add` /
//! `f64::mul_add` and exact PostgreSQL row-major raising-order parity.

pub mod agg_root;
pub mod approx;
pub mod arith;
pub mod ast;
pub mod cal;
pub mod col_scan;
pub mod datebin;
pub mod datum;
pub mod dim_cache;
pub mod dim_cache_keyed;
pub mod exec;
pub mod exists_raise;
pub mod explain;
pub mod ext;
pub mod fail;
pub mod gpu;
pub mod group;
pub mod ir;
pub mod jsonb_check;
pub mod jsonb_exact;
pub mod jsonb_order;
pub mod late_gates;
pub mod lateral_keys;
pub mod lateral_memo;
pub mod num_affine;
pub mod pipe;
pub mod str;
pub mod stream;
pub mod val_cache;
pub mod vexpr_plan;

pub use crate::str::url_host;
pub use crate::str::utf8_char_len;
pub use arith::{
    ArithF32Args, ArithF64Args, ArithI16Args, ArithI32Args, ArithI64Args, arith_f32, arith_f64,
    arith_i16, arith_i32, arith_i64,
};
pub use cal::{
    END_TS_US, ExtractOutput, MIN_TS_US, TS_NEG_INF, TS_POS_INF, USECS_PER_DAY, USECS_PER_HOUR,
    VxField, VxUnit, ZoneOff, ZonePiece, vcal_date_to_ts, vcal_date_trunc, vcal_extract_date,
    vcal_extract_ts,
};
pub use fail::{FailTracker, VexprErrKind};
pub use ir::VecOpCode;
pub use val_cache::{
    VAL_CACHE_INIT_CAP, VAL_CACHE_MAX_BYTES, VAL_CACHE_MAX_CAP, VAL_CACHE_MAX_ENTRIES,
    VAL_CACHE_MAX_KEY_LEN,
};
