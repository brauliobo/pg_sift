#![forbid(unsafe_code)]
//! Safe columnar vectors, batch selections, exact accumulators, `ArgExt`, and
//! vectorized 3VL `FILTER` / `InSet` evaluation for Sift.
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`) reusing `sift-simd`, `sift-shred`,
//! `sift-alloc`, and `sift-host`.

pub mod acc;
pub mod acc_wide;
pub mod adapt;
pub mod argext;
pub mod batch;
pub mod cte_plan_ops;
pub mod filter;
pub mod float_ord;
pub mod fsum;
pub mod inset;
pub mod par_compute;
pub mod pivot;
pub mod scope_plan_ops;
pub mod str_view;
pub mod types;
pub mod vec;
pub mod winvar;

pub use acc::{
    AGGW_NAN, AccWide, AggAcc, AvgAcc, FSumState, FloatSumAcc, FloatSumMode, MinMaxAcc, MinMaxVal,
    MomKind, NeumaierSum, RawAcc32, WelfordAcc,
};
pub use adapt::{
    AFILT_ALPHA, AFILT_EPOCH, AFILT_EXPLORE, AFILT_HYSTERESIS, AFILT_SAMPLE, AFILT_W_IO_COLD,
    AFILT_W_IO_WARM, AFILT_WARMUP, AFILT_WINDOW, AdaptiveFilter, ConjunctInit, ConjunctState,
    CostClass, cost_class_ns,
};
pub use argext::{
    ArgDir, ArgExt, ArgExtI64Acc, ArgExtVal, ORD_SIGN64, argext_better, argext_cmp_key,
    ord_u64_of_f64, ord_u64_of_i64,
};
pub use batch::{BatchCol, BatchIter, BatchSel, FilterAllTrueGuard, FilterProofMask, ScanBatch};
pub use filter::{
    CLAUSE_MAX_PREDS, FilterClause, FilterPivot, FilterPred, FirstRaise, PIVOT_MAX_FILTERS,
    PredConst, PredOp, check_clause_raises, clause_pred_reach, clause_union_rows,
    pivot_transpose64,
};
pub use float_ord::{
    AGG_NUMERIC_MAX_DIGITS, AGG_NUMERIC_SIGN_NAN, AGG_NUMERIC_SIGN_NEG, AGG_NUMERIC_SIGN_POS,
    NanFoldTable, NanOp, PgWireDigits, f8_add, f8_cmp, f8_eq, f8_inf_nan, f8_is_signaling,
    f8_quiet, f8_takes, f8_total_cmp, i128_to_pg_digits, ldexp_f64, wide_to_pg_digits,
};
pub use inset::{
    DenseI32Lut, INSET_DENSE_LUT_MAX_SPAN, INSET_DICT_LUT_MAX, INSET_EMPTY_SENTINEL,
    INSET_PLAIN_LIMIT, InSet, IntInSet,
};
pub use vec::{
    AggBudget, AggMemComp, ArrayLayout, BitMask2048, BitMaskIter, ByteArena, CellState, ColData,
    ColVec, ConstVal, DictView, ELEM_KIND_ABSENT, ELEM_KIND_JNULL, ELEM_KIND_VALUE, GRAN_ROWS,
    Interval16, NanMask, Num256, OffsetStrView, OwnedColData, OwnedColVec, OwnedConstVal,
    OwnedDict, PgDatum, PgTypeMeta, SEL_SLACK, STRVIEW_INLINE_MAX, SpineKeyKind, StrView, Uuid16,
    VEC_ALIGN, VEC_LEN, VEC_PAD, VEC_WORDS, Validity, VariantExcEntry, VariantExcStream,
    VariantKind, VecTag, tail_word_mask, vec_word_count,
};
