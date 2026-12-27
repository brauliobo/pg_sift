#![forbid(unsafe_code)]
//! Safe columnar vectors, batch selections, exact accumulators, `ArgExt`, and
//! vectorized 3VL `FILTER` / `InSet` evaluation for Sift.
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`) reusing `sift-simd`, `sift-shred`,
//! `sift-alloc`, and `sift-host`.

pub mod acc_wide;
pub mod adapt;
pub mod argext;
pub mod cte_plan_ops;
pub mod float_ord;
pub mod fsum;
pub mod par_compute;
pub mod pivot;
pub mod scope_plan_ops;
pub mod str_view;
pub mod types;
pub mod vec;
pub mod winvar;

pub use acc_wide::AccWide;
pub(crate) use acc_wide::WelfordAcc;
pub use adapt::{
    AFILT_ALPHA, AFILT_EPOCH, AFILT_EXPLORE, AFILT_HYSTERESIS, AFILT_SAMPLE, AFILT_W_IO_COLD,
    AFILT_W_IO_WARM, AFILT_WARMUP, AFILT_WINDOW, CostClass, cost_class_ns,
};
pub use argext::{ArgExtVal, argext_cmp_key, ord_u64_of_f64};
pub use float_ord::{NanFoldTable, NanOp, f8_add, f8_cmp, f8_is_signaling, f8_quiet, f8_total_cmp};
pub use fsum::{FloatSumMode, RawAcc32};
pub use pivot::{PIVOT_MAX_FILTERS, pivot_transpose64};
pub use vec::{
    BitMask2048, ByteArena, ColData, ColVec, ConstVal, ELEM_KIND_JNULL, Interval16, Num256,
    OffsetStrView, OwnedColData, OwnedColVec, OwnedConstVal, PgDatum, PgTypeMeta, SEL_SLACK,
    STRVIEW_INLINE_MAX, StrView, Uuid16, VEC_ALIGN, VEC_LEN, VEC_PAD, VEC_WORDS, Validity, VecTag,
    vec_word_count,
};
