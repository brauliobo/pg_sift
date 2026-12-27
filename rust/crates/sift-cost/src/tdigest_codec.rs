//! Pure-Rust t-digest quantile interpolation and `TDG1` binary wire codec.

use sift_abi::bytes::u32_at;
use sift_abi::bytes::u64_at;
pub(crate) const TD_MAGIC: u32 = 0x5444_4731; // "TDG1"
pub const TD_WIRE_HDR_BYTES: usize = 64;
pub(crate) const TD_DEFAULT_COMPRESSION: f64 = 100.0;

/// C-ABI mirror of `SiftTDigestCentroid` (`src/agg/osa/ffi.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SiftTDigestCentroid {
    pub mean: f64,
    pub weight: f64,
}

/// Scalar metadata of a t-digest state for quantile evaluation and wire encoding.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TDigestMeta {
    pub compression: f64,
    pub total_weight: f64,
    pub min_val: f64,
    pub max_val: f64,
    pub neg_inf_count: u64,
    pub pos_inf_count: u64,
    pub nan_count: u64,
}

impl TDigestMeta {
    #[inline]
    pub(crate) fn total_count_f64(&self) -> f64 {
        (self.neg_inf_count as f64)
            + self.total_weight
            + (self.pos_inf_count as f64)
            + (self.nan_count as f64)
    }

    #[inline]
    pub fn total_count_u64(&self) -> u64 {
        self.neg_inf_count
            + (self.total_weight.round() as u64)
            + self.pos_inf_count
            + self.nan_count
    }

    /// Classifies `x` if it is NaN or +/-Infinity, updating the corresponding counter.
    #[inline]
    pub fn record_special(&mut self, x: f64) -> bool {
        if x.is_nan() {
            self.nan_count += 1;
            return true;
        }
        if x.is_infinite() {
            if x < 0.0 {
                self.neg_inf_count += 1;
            } else {
                self.pos_inf_count += 1;
            }
            return true;
        }
        false
    }
}

/// Interpolates continuous quantile at rank `target in [0, meta.total_weight)`.
pub(crate) fn interp_finite_quantile(
    meta: &TDigestMeta,
    cents: &[SiftTDigestCentroid],
    target: f64,
) -> f64 {
    let Some((&first, rest)) = cents.split_first() else {
        return f64::NAN;
    };
    let Some(&last) = rest.last() else {
        return first.mean;
    };
    let half_first = first.weight * 0.5;
    if target <= half_first {
        return if first.weight <= 1.0 {
            meta.min_val
        } else {
            meta.min_val + (first.mean - meta.min_val) * (target / half_first)
        };
    }
    let half_last = last.weight * 0.5;
    let tail_start = meta.total_weight - half_last;
    if target >= tail_start {
        return if last.weight <= 1.0 {
            meta.max_val
        } else {
            last.mean + (meta.max_val - last.mean) * ((target - tail_start) / half_last)
        };
    }
    let mut acc = half_first;
    for pair in cents.windows(2) {
        let dw = (pair[0].weight + pair[1].weight) * 0.5;
        if acc + dw >= target {
            let z = if dw > 0.0 { (target - acc) / dw } else { 0.0 };
            return pair[0].mean + (pair[1].mean - pair[0].mean) * z;
        }
        acc += dw;
    }
    meta.max_val
}

/// Evaluates continuous quantile `q in [0, 1]` from compressed centroids and metadata.
pub fn eval_quantile(meta: &TDigestMeta, cents: &[SiftTDigestCentroid], q: f64) -> f64 {
    let total = meta.total_count_f64();
    if total <= 0.0 {
        return f64::NAN;
    }
    if q <= 0.0 {
        return if meta.neg_inf_count > 0 {
            f64::NEG_INFINITY
        } else if !cents.is_empty() {
            meta.min_val
        } else if meta.pos_inf_count > 0 {
            f64::INFINITY
        } else {
            f64::NAN
        };
    }
    if q >= 1.0 {
        return if meta.nan_count > 0 {
            f64::NAN
        } else if meta.pos_inf_count > 0 {
            f64::INFINITY
        } else if !cents.is_empty() {
            meta.max_val
        } else {
            f64::NEG_INFINITY
        };
    }
    let idx = q * total - (meta.neg_inf_count as f64);
    if idx < 0.0 {
        f64::NEG_INFINITY
    } else if idx < meta.total_weight {
        interp_finite_quantile(meta, cents, idx)
    } else if idx - meta.total_weight < (meta.pos_inf_count as f64) {
        f64::INFINITY
    } else {
        f64::NAN
    }
}

/// Evaluates discrete quantile `q in [0, 1]` from compressed centroids and metadata.
pub fn eval_disc(meta: &TDigestMeta, cents: &[SiftTDigestCentroid], q: f64) -> f64 {
    let total = meta.total_count_f64();
    if total <= 0.0 {
        return f64::NAN;
    }
    let mut idx = (q * total).ceil().max(1.0);
    if idx <= (meta.neg_inf_count as f64) {
        return f64::NEG_INFINITY;
    }
    idx -= meta.neg_inf_count as f64;
    if idx <= meta.total_weight {
        let mut acc = 0.0;
        for c in cents {
            acc += c.weight;
            if acc >= idx {
                return c.mean;
            }
        }
        return meta.max_val;
    }
    if idx - meta.total_weight <= (meta.pos_inf_count as f64) {
        f64::INFINITY
    } else {
        f64::NAN
    }
}

/// Encodes `meta` and `cents` into `TDG1` wire format in `out`, returning bytes written or `0`.
pub fn encode_wire(meta: &TDigestMeta, cents: &[SiftTDigestCentroid], out: &mut [u8]) -> usize {
    let need = TD_WIRE_HDR_BYTES + cents.len() * 16;
    if out.len() < need {
        return 0;
    }
    let comp = if meta.compression >= 20.0 {
        meta.compression
    } else {
        TD_DEFAULT_COMPRESSION
    };
    out[0..4].copy_from_slice(&TD_MAGIC.to_le_bytes());
    out[4..8].copy_from_slice(&(cents.len() as u32).to_le_bytes());
    let hdr_u64s = [
        comp.to_bits(),
        meta.total_weight.to_bits(),
        meta.min_val.to_bits(),
        meta.max_val.to_bits(),
        meta.neg_inf_count,
        meta.pos_inf_count,
        meta.nan_count,
    ];
    for (i, v) in hdr_u64s.into_iter().enumerate() {
        let off = 8 + i * 8;
        out[off..off + 8].copy_from_slice(&v.to_le_bytes());
    }
    for (i, c) in cents.iter().enumerate() {
        let off = TD_WIRE_HDR_BYTES + i * 16;
        out[off..off + 8].copy_from_slice(&c.mean.to_bits().to_le_bytes());
        out[off + 8..off + 16].copy_from_slice(&c.weight.to_bits().to_le_bytes());
    }
    need
}

/// Validates and decodes the `TDG1` header, returning `(meta, ncents)`.
pub fn decode_wire_header(bytes: &[u8]) -> Option<(TDigestMeta, u32)> {
    if bytes.len() < TD_WIRE_HDR_BYTES {
        return None;
    }
    let ncents = u32_at(bytes, 4);
    if u32_at(bytes, 0) != TD_MAGIC || bytes.len() != TD_WIRE_HDR_BYTES + (ncents as usize) * 16 {
        return None;
    }
    let comp = f64::from_bits(u64_at(bytes, 8));
    let meta = TDigestMeta {
        compression: if comp >= 20.0 {
            comp
        } else {
            TD_DEFAULT_COMPRESSION
        },
        total_weight: f64::from_bits(u64_at(bytes, 16)),
        min_val: f64::from_bits(u64_at(bytes, 24)),
        max_val: f64::from_bits(u64_at(bytes, 32)),
        neg_inf_count: u64_at(bytes, 40),
        pos_inf_count: u64_at(bytes, 48),
        nan_count: u64_at(bytes, 56),
    };
    Some((meta, ncents))
}

/// Decodes `dst.len()` centroids from a validated `TDG1` payload.
pub fn decode_wire_centroids(bytes: &[u8], dst: &mut [SiftTDigestCentroid]) {
    for (i, slot) in dst.iter_mut().enumerate() {
        let off = TD_WIRE_HDR_BYTES + i * 16;
        *slot = SiftTDigestCentroid {
            mean: f64::from_bits(u64_at(bytes, off)),
            weight: f64::from_bits(u64_at(bytes, off + 8)),
        };
    }
}
