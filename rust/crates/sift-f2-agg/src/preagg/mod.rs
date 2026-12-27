//! Format 2 Pre-Aggregate Execution Engine (`src/col/f2/agg/preagg*.c`).
//!
//! Covers PAG2 v8/v9 SoA cell folding, `SIFT_PCUBE_ELEM_ENUM` & bin folding,
//! zone-map projected block reads (`PreaggReadSpec`), and stored + live L0 overlay.

pub mod core_bind;
pub mod cost_model;
pub mod live_engine;
pub mod meas_acc;
pub mod plan_live;
pub mod source_rank;

pub use meas_acc::{
    FloatMeasInput, IntMeasInput, MeasAccResult, dim_key_meas_acc, float_sum_overflowed,
    strview_pack_inline, try_float_meas_acc, try_int_meas_acc, uuid_be_words,
};
