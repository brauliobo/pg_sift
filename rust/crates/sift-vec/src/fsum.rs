//! Floating-point summation accumulators (`FSumState`, `NeumaierSum`, `FloatSumAcc`)
//! and ABI-compatible 32-byte `RawAcc32`.
//!
//! Mirrors `src/agg/accumulator.h` and `src/agg/ffi.h`.

/// 32-byte ABI-compatible raw accumulator slot (`AggAcc` in `src/agg/ffi.h`).
pub use sift_abi::ffi::CSiftAggAcc as RawAcc32;

const FSUM_BITS: i32 = 26;
const FSUM_MASK: u128 = (1u128 << FSUM_BITS) - 1;

/// Top bin index for a finite non-zero IEEE-754 `f64` value in the 26-bit fixed grid.
#[inline]
pub fn fsum_top_of(x: f64) -> i32 {
    let u = x.to_bits();
    let e = ((u >> 52) & 0x7FF) as i32;
    let pos = if e != 0 { e - 1 } else { 0 };
    (pos + 52) / FSUM_BITS
}

/// Decomposes finite non-zero `x` into signed 3-bin deltas aligned to `top`.
#[inline]
pub fn fsum_split_cols(x: f64, top: i32) -> [i64; 3] {
    let u = x.to_bits();
    let e = ((u >> 52) & 0x7FF) as i32;
    let m = (u & ((1u64 << 52) - 1)) | if e != 0 { 1u64 << 52 } else { 0 };
    let pos = if e != 0 { e - 1 } else { 0 };
    let s = pos - FSUM_BITS * (top - 2);
    let t: u128 = if s >= 0 {
        u128::from(m) << (s as u32)
    } else if -s < 64 {
        u128::from(m >> ((-s) as u32))
    } else {
        0
    };
    let d0 = (t >> (2 * FSUM_BITS as u32)) as i64;
    let d1 = ((t >> (FSUM_BITS as u32)) & FSUM_MASK) as i64;
    let d2 = (t & FSUM_MASK) as i64;
    if (u >> 63) != 0 {
        [-d0, -d1, -d2]
    } else {
        [d0, d1, d2]
    }
}

/// Floating-point summation strategy for `AggAcc::SumF64` / `AvgAcc::F64`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum FloatSumMode {
    /// Order-independent 3-bin 26-bit fixed-grid accumulator (`src/agg/accumulator.h`).
    #[default]
    FSumGrid,
    /// Neumaier compensated summation (`sum + compensation`).
    Neumaier,
    /// Strict PostgreSQL row-order `float8pl` summation (`sift.agg_exact_float`).
    ExactRowOrder,
    /// Fixed 8-lane SIMD reduction tree (`sift_simd::agg::sum_f64`).
    FastTree,
}
