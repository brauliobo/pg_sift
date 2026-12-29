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

/// Pre-aggregate granularity `SIFT_PREAGG_PART` (`0`).
pub const PREAGG_GRANULARITY_PART: u32 = 0;
/// Pre-aggregate granularity `SIFT_PREAGG_GRANULE` (`1`).
pub const PREAGG_GRANULARITY_GRANULE: u32 = 1;
/// Pre-aggregate granularity `SIFT_PREAGG_GLOBAL` (`2`).
pub const PREAGG_GRANULARITY_GLOBAL: u32 = 2;

/// True when a pre-aggregate index stores records per-granule on disk:
/// either its declared granularity is granule or it has a lookup declaration
/// (`granularity == PART` with `has_lookup == true` stores per-granule).
#[inline]
pub const fn is_per_granule(granularity: u32, has_lookup: bool) -> bool {
    granularity == PREAGG_GRANULARITY_GRANULE || has_lookup
}
