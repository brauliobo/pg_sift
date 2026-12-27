//! Safe Rust measure-to-accumulator conversion and image packing helpers for
//! `src/col/f2/agg/preagg_cells.c` (`f2e_f2agg_ffi/preagg_cells/acc.rs`).

use sift_abi::agg::{
    SAGG_AVG, SAGG_BOOL_AND, SAGG_BOOL_OR, SAGG_COUNT, SAGG_MAX, SAGG_MIN, SAGG_SUM,
};

pub(crate) const SIFT_PM_HAS_NAN: u32 = 1 << 0;
pub(crate) const SIFT_PM_HAS_PINF: u32 = 1 << 1;
pub(crate) const SIFT_PM_HAS_NINF: u32 = 1 << 2;
pub(crate) const SIFT_PM_HAS_NONNAN: u32 = 1 << 6;
pub(crate) const SIFT_PM_SUM_NEG_ZERO: u32 = 1 << 7;

/// Safe Rust view of an integer `SiftPreaggMeasure`.
#[derive(Copy, Clone, Debug, Default)]
pub struct IntMeasInput {
    pub count_nonnull: u64,
    pub sum_lo: i64,
    pub sum_hi: i64,
    pub min_i: i64,
    pub max_i: i64,
}

/// Safe Rust view of a float `SiftPreaggMeasure`.
#[derive(Copy, Clone, Debug, Default)]
pub struct FloatMeasInput {
    pub count_nonnull: u64,
    pub flags: u32,
    pub sum_hi: f64,
    pub sum_lo: f64,
    pub min_f: f64,
    pub max_f: f64,
}

/// Result of converting a preagg measure to an aggregate accumulator.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum MeasAccResult {
    /// Direct integer/bit accumulator fields `(n, v0, v1)`.
    Direct { n: i64, v0: u64, v1: i64 },
    /// Compensated float64 sum/avg accumulator `(hi, lo, n)`.
    FloatSum { hi: f64, lo: f64, n: i64 },
    /// Float sum overflowed finite double representation (fallback to raw scan).
    Overflow,
}

/// Returns `true` when a float `SUM`/`AVG` measure overflowed finite IEEE-754 representation.
#[inline]
pub fn float_sum_overflowed(agg_kind: u32, is_float: bool, m: FloatMeasInput) -> bool {
    if (agg_kind != SAGG_SUM && agg_kind != SAGG_AVG) || !is_float || m.count_nonnull == 0 {
        return false;
    }
    if (m.flags & (SIFT_PM_HAS_NAN | SIFT_PM_HAS_PINF | SIFT_PM_HAS_NINF)) != 0 {
        return false;
    }
    !(m.sum_hi.is_finite() && m.sum_lo.is_finite())
}

/// Decides compensated float64 sum/avg inputs for `float_sum_acc`.
#[inline]
pub(crate) fn float_sum_acc_decision(
    m: FloatMeasInput,
    avg: bool,
    nan_val: f64,
    inf_nan: f64,
) -> MeasAccResult {
    let n = m.count_nonnull as i64;
    if (m.flags & SIFT_PM_HAS_NAN) != 0 {
        let _ = avg;
        MeasAccResult::FloatSum {
            hi: nan_val,
            lo: 0.0,
            n,
        }
    } else if (m.flags & SIFT_PM_HAS_PINF) != 0 && (m.flags & SIFT_PM_HAS_NINF) != 0 {
        MeasAccResult::FloatSum {
            hi: inf_nan,
            lo: 0.0,
            n,
        }
    } else if (m.flags & SIFT_PM_HAS_PINF) != 0 {
        MeasAccResult::FloatSum {
            hi: f64::INFINITY,
            lo: 0.0,
            n,
        }
    } else if (m.flags & SIFT_PM_HAS_NINF) != 0 {
        MeasAccResult::FloatSum {
            hi: f64::NEG_INFINITY,
            lo: 0.0,
            n,
        }
    } else if !m.sum_hi.is_finite() || !m.sum_lo.is_finite() {
        MeasAccResult::Overflow
    } else if (m.flags & SIFT_PM_SUM_NEG_ZERO) != 0 {
        MeasAccResult::FloatSum {
            hi: -0.0,
            lo: -0.0,
            n,
        }
    } else {
        MeasAccResult::FloatSum {
            hi: m.sum_hi,
            lo: m.sum_lo,
            n,
        }
    }
}

/// Converts an integer preagg measure into accumulator fields.
#[inline]
pub const fn try_int_meas_acc(kind: u32, m: IntMeasInput) -> MeasAccResult {
    let n = m.count_nonnull as i64;
    if kind == SAGG_COUNT || m.count_nonnull == 0 {
        return MeasAccResult::Direct { n, v0: 0, v1: 0 };
    }
    if kind == SAGG_BOOL_OR || kind == SAGG_BOOL_AND {
        let val = if kind == SAGG_BOOL_OR {
            m.max_i
        } else {
            m.min_i
        };
        return MeasAccResult::Direct {
            n,
            v0: if val != 0 { 1 } else { 0 },
            v1: 0,
        };
    }
    if kind == SAGG_SUM || kind == SAGG_AVG {
        return MeasAccResult::Direct {
            n,
            v0: m.sum_lo as u64,
            v1: m.sum_hi,
        };
    }
    let v = if kind == SAGG_MIN { m.min_i } else { m.max_i };
    MeasAccResult::Direct {
        n,
        v0: v as u64,
        v1: 0,
    }
}

/// Converts a float preagg measure into accumulator fields.
#[inline]
pub fn try_float_meas_acc(
    kind: u32,
    m: FloatMeasInput,
    nan_val: f64,
    inf_nan: f64,
) -> MeasAccResult {
    let n = m.count_nonnull as i64;
    if kind == SAGG_COUNT || m.count_nonnull == 0 {
        return MeasAccResult::Direct { n, v0: 0, v1: 0 };
    }
    if kind == SAGG_SUM || kind == SAGG_AVG {
        return float_sum_acc_decision(m, kind == SAGG_AVG, nan_val, inf_nan);
    }
    let v = if kind == SAGG_MAX {
        if (m.flags & SIFT_PM_HAS_NAN) != 0 {
            nan_val
        } else {
            m.max_f
        }
    } else if (m.flags & SIFT_PM_HAS_NONNAN) != 0 {
        m.min_f
    } else {
        nan_val
    };
    MeasAccResult::Direct {
        n,
        v0: v.to_bits(),
        v1: 0,
    }
}

/// Converts a dimension key value repeated `row_count` times into an integer measure accumulator.
#[inline]
pub const fn dim_key_meas_acc(
    agg_kind: u32,
    key_val: i64,
    row_count: u64,
    nonnull: bool,
) -> MeasAccResult {
    if !nonnull {
        return MeasAccResult::Direct { n: 0, v0: 0, v1: 0 };
    }
    if agg_kind == SAGG_BOOL_OR || agg_kind == SAGG_BOOL_AND {
        return MeasAccResult::Direct {
            n: row_count as i64,
            v0: if key_val != 0 { 1 } else { 0 },
            v1: 0,
        };
    }
    if matches!(agg_kind, SAGG_MIN | SAGG_MAX | SAGG_SUM | SAGG_AVG) {
        let prod = (key_val as i128).wrapping_mul(row_count as i128);
        return try_int_meas_acc(
            agg_kind,
            IntMeasInput {
                count_nonnull: row_count,
                sum_lo: prod as u64 as i64,
                sum_hi: (prod >> 64) as i64,
                min_i: key_val,
                max_i: key_val,
            },
        );
    }
    MeasAccResult::Direct {
        n: row_count as i64,
        v0: 0,
        v1: 0,
    }
}

/// Decodes a 16-byte big-endian UUID into `[hi, lo]` words.
#[inline]
pub fn uuid_be_words(bytes: &[u8]) -> [u64; 2] {
    if bytes.len() < 16 {
        return [0, 0];
    }
    let hi = u64::from_be_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]);
    let lo = u64::from_be_bytes([
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
    ]);
    [hi, lo]
}

/// Packs up to 12 inline bytes of a string view into `(prefix, inline_tail)` where `is_inline`
/// is `bytes.len() <= 12`.
#[inline]
pub fn strview_pack_inline(bytes: &[u8]) -> ([u8; 4], [u8; 8], bool) {
    let mut prefix = [0u8; 4];
    let pfx_len = bytes.len().min(4);
    prefix[..pfx_len].copy_from_slice(&bytes[..pfx_len]);
    let mut tail = [0u8; 8];
    let is_inline = bytes.len() <= 12;
    if is_inline && bytes.len() > 4 {
        let tlen = bytes.len() - 4;
        tail[..tlen].copy_from_slice(&bytes[4..bytes.len()]);
    }
    (prefix, tail, is_inline)
}
