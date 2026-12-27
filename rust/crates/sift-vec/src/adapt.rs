//! Adaptive non-raising conjunct ordering (`SiftAdaptiveFilter`).
//!
//! Exact port of `src/agg/filter_adapt.{h,c}`:
//! - Tracks per-conjunct EWMA pass rate, CPU ns/row, and I/O bytes/row.
//! - Reorders only non-raising conjuncts (`barrier_group == 0`) within contiguous
//!   segments separated by raising barriers (`barrier_group >= 1`), guaranteeing
//!   PostgreSQL raising-order parity.
//! - Applies 15% hysteresis (`0.85`), clusters same-column conjuncts, and runs a
//!   periodic exploration probe every 64 granules.

pub const AFILT_WARMUP: u32 = 4;
pub const AFILT_EPOCH: u32 = 16;
pub const AFILT_EXPLORE: u32 = 64;
pub const AFILT_SAMPLE: u32 = 4;
pub const AFILT_HYSTERESIS: f64 = 0.85;
pub const AFILT_ALPHA: f64 = 0.25;
pub const AFILT_W_IO_WARM: f64 = 0.05;
pub const AFILT_W_IO_COLD: f64 = 0.8;
pub const AFILT_WINDOW: u32 = 32;

/// Prior cost class of a conjunct before runtime measurements (`SiftCostClass`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum CostClass {
    Const = 0,
    BoolBits = 1,
    Rle = 2,
    DictBitset = 3,
    Delta = 4,
    Num64 = 5,
    Fsst = 6,
    DimSemi = 7,
    StrBlock = 8,
}

/// Prior nanoseconds per row for a `CostClass` (`sift_cost_class_ns`).
#[inline]
pub const fn cost_class_ns(c: CostClass) -> f64 {
    match c {
        CostClass::Const => 0.1,
        CostClass::BoolBits => 0.2,
        CostClass::Rle => 0.3,
        CostClass::DictBitset => 0.8,
        CostClass::Delta => 1.2,
        CostClass::Num64 => 1.5,
        CostClass::Fsst => 3.0,
        CostClass::DimSemi => 4.0,
        CostClass::StrBlock => 15.0,
    }
}
