//! Mergeable streaming T-Digest sketch (Dunning k1 scale) for approximate
//! quantiles with exact min/max and PostgreSQL float8 total ordering (`NaN > +Inf`).
//!
//! Exact safe port of `src/agg/osa/tdigest.c`, with zero `f64::mul_add`.

use sift_abi::bytes::u32_at;
use sift_abi::bytes::u64_at;
use std::cmp::Ordering;

use sift_host::SiftError;

/// Default T-Digest compression factor (`SIFT_TDIGEST_DEFAULT_COMPRESSION`).
pub const TDIGEST_DEFAULT_COMPRESSION: f64 = 200.0;
/// Minimum unmerged sample buffer capacity (`SIFT_TDIGEST_BUF_MIN`).
pub const TDIGEST_BUF_MIN: usize = 256;

const TD_MAGIC: u32 = 0x5444_4731; // "TDG1"
const TD_WIRE_HDR_BYTES: usize = 64;

/// Single weighted centroid inside a [`TDigest`].
pub use sift_abi::ffi::CSiftTDigestCentroid as TDigestCentroid;

/// Streaming mergeable T-Digest sketch (`SiftTDigest`).
#[derive(Clone, Debug)]
pub struct TDigest {
    compression: f64,
    total_weight: f64,
    min_val: f64,
    max_val: f64,
    neg_inf_count: u64,
    pos_inf_count: u64,
    nan_count: u64,
    cents: Vec<TDigestCentroid>,
    buf: Vec<f64>,
}

impl Default for TDigest {
    fn default() -> Self {
        Self::new(TDIGEST_DEFAULT_COMPRESSION)
    }
}

#[derive(Debug)]
pub struct FromRawArgs {
    pub compression: f64,
    pub total_weight: f64,
    pub min_val: f64,
    pub max_val: f64,
    pub neg_inf_count: u64,
    pub pos_inf_count: u64,
    pub nan_count: u64,
    pub cents: Vec<TDigestCentroid>,
    pub buf: Vec<f64>,
}
impl TDigest {
    pub fn new(compression: f64) -> Self {
        Self {
            compression: if compression >= 20.0 {
                compression
            } else {
                TDIGEST_DEFAULT_COMPRESSION
            },
            total_weight: 0.0,
            min_val: f64::INFINITY,
            max_val: f64::NEG_INFINITY,
            neg_inf_count: 0,
            pos_inf_count: 0,
            nan_count: 0,
            cents: Vec::new(),
            buf: Vec::new(),
        }
    }

    #[inline]
    pub const fn compression(&self) -> f64 {
        self.compression
    }

    #[inline]
    pub const fn total_weight(&self) -> f64 {
        self.total_weight
    }

    #[inline]
    pub const fn min_val(&self) -> f64 {
        self.min_val
    }

    #[inline]
    pub const fn max_val(&self) -> f64 {
        self.max_val
    }

    #[inline]
    pub const fn neg_inf_count(&self) -> u64 {
        self.neg_inf_count
    }

    #[inline]
    pub const fn pos_inf_count(&self) -> u64 {
        self.pos_inf_count
    }

    #[inline]
    pub const fn nan_count(&self) -> u64 {
        self.nan_count
    }

    #[inline]
    pub fn centroids(&self) -> &[TDigestCentroid] {
        &self.cents
    }

    #[inline]
    pub fn buf(&self) -> &[f64] {
        &self.buf
    }

    /// Reconstructs a [`TDigest`] from raw fields (for C-ABI `SiftTDigest` bridge).
    pub fn from_raw(
        FromRawArgs {
            compression,
            total_weight,
            min_val,
            max_val,
            neg_inf_count,
            pos_inf_count,
            nan_count,
            cents,
            buf,
        }: FromRawArgs,
    ) -> Self {
        Self {
            compression: if compression >= 20.0 {
                compression
            } else {
                TDIGEST_DEFAULT_COMPRESSION
            },
            total_weight,
            min_val,
            max_val,
            neg_inf_count,
            pos_inf_count,
            nan_count,
            cents,
            buf,
        }
    }

    #[inline]
    pub fn count(&self) -> u64 {
        self.neg_inf_count
            + (self.total_weight.round() as u64)
            + self.pos_inf_count
            + self.nan_count
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.count() == 0
    }

    #[inline]
    fn buf_limit(&self) -> usize {
        ((self.compression * 5.0) as usize).max(TDIGEST_BUF_MIN)
    }

    #[inline]
    fn add_special(&mut self, x: f64) -> bool {
        if x.is_nan() {
            self.nan_count += 1;
            return true;
        }
        if x.is_infinite() {
            if x.is_sign_negative() {
                self.neg_inf_count += 1;
            } else {
                self.pos_inf_count += 1;
            }
            return true;
        }
        false
    }

    /// Inserts one `f64` observation.
    pub fn add(&mut self, x: f64) {
        if self.add_special(x) {
            return;
        }
        if self.buf.len() >= self.buf_limit() {
            self.compress();
        }
        self.buf.push(x);
        self.total_weight += 1.0;
        if x < self.min_val {
            self.min_val = x;
        }
        if x > self.max_val {
            self.max_val = x;
        }
    }

    /// Compresses buffered samples and centroids using the Dunning k1 scale function.
    pub fn compress(&mut self) {
        if self.buf.is_empty() && self.cents.len() <= (self.compression * 1.5) as usize {
            return;
        }
        let nwork = self.cents.len() + self.buf.len();
        if nwork == 0 {
            return;
        }
        let mut work = Vec::with_capacity(nwork);
        work.extend_from_slice(&self.cents);
        for &v in &self.buf {
            work.push(TDigestCentroid {
                mean: v,
                weight: 1.0,
            });
        }
        self.buf.clear();
        self.compress_work(work);
    }

    fn compress_work(&mut self, mut work: Vec<TDigestCentroid>) {
        if work.is_empty() {
            self.cents.clear();
            self.total_weight = 0.0;
            return;
        }
        sift_host::sort::sort_by(&mut work[..], &mut |a, b| {
            a.mean.partial_cmp(&b.mean).unwrap_or(Ordering::Equal)
        });
        let mut total = 0.0;
        for c in &work {
            total += c.weight;
        }
        if work[0].mean < self.min_val {
            self.min_val = work[0].mean;
        }
        if work[work.len() - 1].mean > self.max_val {
            self.max_val = work[work.len() - 1].mean;
        }

        let mut out = Vec::with_capacity((self.compression as usize).min(work.len()) + 4);
        let mut cur = work[0];
        let mut weight_so_far = 0.0;
        let mut k_limit = k1_scale(0.0, self.compression) + 1.0;

        for item in &work[1..] {
            let next_w = cur.weight + item.weight;
            let q_next = (weight_so_far + next_w) / total;
            if k1_scale(q_next, self.compression) <= k_limit {
                cur.mean += (item.mean - cur.mean) * (item.weight / next_w);
                cur.weight = next_w;
            } else {
                out.push(cur);
                weight_so_far += cur.weight;
                k_limit = k1_scale(weight_so_far / total, self.compression) + 1.0;
                cur = *item;
            }
        }
        out.push(cur);
        self.cents = out;
        self.total_weight = total;
    }

    /// Merges another `TDigest` into `self`.
    pub fn merge(&mut self, other: &Self) {
        self.neg_inf_count += other.neg_inf_count;
        self.pos_inf_count += other.pos_inf_count;
        self.nan_count += other.nan_count;
        if other.cents.is_empty() && other.buf.is_empty() {
            return;
        }
        if other.min_val < self.min_val {
            self.min_val = other.min_val;
        }
        if other.max_val > self.max_val {
            self.max_val = other.max_val;
        }
        let mut work = Vec::with_capacity(
            self.cents.len() + self.buf.len() + other.cents.len() + other.buf.len(),
        );
        work.extend_from_slice(&self.cents);
        for &v in &self.buf {
            work.push(TDigestCentroid {
                mean: v,
                weight: 1.0,
            });
        }
        self.buf.clear();
        work.extend_from_slice(&other.cents);
        for &v in &other.buf {
            work.push(TDigestCentroid {
                mean: v,
                weight: 1.0,
            });
        }
        self.compress_work(work);
    }

    /// Estimates continuous quantile `q in [0, 1]` (`sift_tdigest_quantile`).
    pub fn quantile(&mut self, q: f64) -> Option<f64> {
        if !self.buf.is_empty() {
            self.compress();
        }
        let total = (self.neg_inf_count as f64)
            + self.total_weight
            + (self.pos_inf_count as f64)
            + (self.nan_count as f64);
        if total <= 0.0 {
            return None;
        }
        if q <= 0.0 {
            if self.neg_inf_count > 0 {
                return Some(f64::NEG_INFINITY);
            }
            if !self.cents.is_empty() {
                return Some(self.min_val);
            }
            return Some(if self.pos_inf_count > 0 {
                f64::INFINITY
            } else {
                f64::NAN
            });
        }
        if q >= 1.0 {
            if self.nan_count > 0 {
                return Some(f64::NAN);
            }
            if self.pos_inf_count > 0 {
                return Some(f64::INFINITY);
            }
            return Some(if !self.cents.is_empty() {
                self.max_val
            } else {
                f64::NEG_INFINITY
            });
        }
        let mut idx = q * total;
        if idx < (self.neg_inf_count as f64) {
            return Some(f64::NEG_INFINITY);
        }
        idx -= self.neg_inf_count as f64;
        if idx < self.total_weight {
            return Some(self.finite_quantile(idx));
        }
        idx -= self.total_weight;
        if idx < (self.pos_inf_count as f64) {
            return Some(f64::INFINITY);
        }
        Some(f64::NAN)
    }

    fn finite_quantile(&self, target: f64) -> f64 {
        let n = self.cents.len();
        if n == 0 {
            return f64::NAN;
        }
        if n == 1 {
            return self.cents[0].mean;
        }
        let c0 = self.cents[0];
        if target <= c0.weight * 0.5 {
            if c0.weight <= 1.0 {
                return self.min_val;
            }
            return self.min_val + (c0.mean - self.min_val) * (target / (c0.weight * 0.5));
        }
        let cn = self.cents[n - 1];
        let tail_start = self.total_weight - cn.weight * 0.5;
        if target >= tail_start {
            if cn.weight <= 1.0 {
                return self.max_val;
            }
            return cn.mean
                + (self.max_val - cn.mean) * ((target - tail_start) / (cn.weight * 0.5));
        }
        let mut weight_so_far = c0.weight * 0.5;
        for i in 0..n - 1 {
            let dw = (self.cents[i].weight + self.cents[i + 1].weight) * 0.5;
            if weight_so_far + dw >= target {
                let z = if dw > 0.0 {
                    (target - weight_so_far) / dw
                } else {
                    0.0
                };
                return self.cents[i].mean + (self.cents[i + 1].mean - self.cents[i].mean) * z;
            }
            weight_so_far += dw;
        }
        self.max_val
    }

    /// Estimates discrete quantile `q in [0, 1]` (`sift_tdigest_disc`).
    pub fn disc(&mut self, q: f64) -> Option<f64> {
        if !self.buf.is_empty() {
            self.compress();
        }
        let total = (self.neg_inf_count as f64)
            + self.total_weight
            + (self.pos_inf_count as f64)
            + (self.nan_count as f64);
        if total <= 0.0 {
            return None;
        }
        let mut idx = (q * total).ceil().max(1.0);
        if idx <= (self.neg_inf_count as f64) {
            return Some(f64::NEG_INFINITY);
        }
        idx -= self.neg_inf_count as f64;
        if idx <= self.total_weight {
            let mut acc = 0.0;
            for c in &self.cents {
                acc += c.weight;
                if acc >= idx {
                    return Some(c.mean);
                }
            }
            return Some(self.max_val);
        }
        idx -= self.total_weight;
        if idx <= (self.pos_inf_count as f64) {
            return Some(f64::INFINITY);
        }
        Some(f64::NAN)
    }

    /// Serializes to the wire format matching `TdWireHdr` (`TDG1` magic) in `tdigest.c`.
    pub fn encode(&mut self) -> Vec<u8> {
        if !self.buf.is_empty() {
            self.compress();
        }
        let mut out = Vec::with_capacity(TD_WIRE_HDR_BYTES + self.cents.len() * 16);
        out.extend_from_slice(&TD_MAGIC.to_le_bytes());
        out.extend_from_slice(&(self.cents.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.compression.to_bits().to_le_bytes());
        out.extend_from_slice(&self.total_weight.to_bits().to_le_bytes());
        out.extend_from_slice(&self.min_val.to_bits().to_le_bytes());
        out.extend_from_slice(&self.max_val.to_bits().to_le_bytes());
        out.extend_from_slice(&self.neg_inf_count.to_le_bytes());
        out.extend_from_slice(&self.pos_inf_count.to_le_bytes());
        out.extend_from_slice(&self.nan_count.to_le_bytes());
        for c in &self.cents {
            out.extend_from_slice(&c.mean.to_bits().to_le_bytes());
            out.extend_from_slice(&c.weight.to_bits().to_le_bytes());
        }
        out
    }

    /// Decodes from wire format produced by [`TDigest::encode`].
    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < TD_WIRE_HDR_BYTES {
            return Err(SiftError::corrupt_data("truncated T-Digest header"));
        }
        let magic = u32_at(bytes, 0);
        let ncents = u32_at(bytes, 4) as usize;
        if magic != TD_MAGIC || bytes.len() != TD_WIRE_HDR_BYTES + ncents * 16 {
            return Err(
                SiftError::corrupt_data("invalid T-Digest wire payload").with_detail(format!(
                    "magic=0x{magic:08x}, ncents={ncents}, len={}",
                    bytes.len()
                )),
            );
        }
        let rd_u64 = |off: usize| -> u64 { u64_at(bytes, off) };
        let compression = f64::from_bits(rd_u64(8));
        let total_weight = f64::from_bits(rd_u64(16));
        let min_val = f64::from_bits(rd_u64(24));
        let max_val = f64::from_bits(rd_u64(32));
        let neg_inf_count = rd_u64(40);
        let pos_inf_count = rd_u64(48);
        let nan_count = rd_u64(56);

        let mut cents = Vec::with_capacity(ncents);
        for i in 0..ncents {
            let o = TD_WIRE_HDR_BYTES + i * 16;
            cents.push(TDigestCentroid {
                mean: f64::from_bits(rd_u64(o)),
                weight: f64::from_bits(rd_u64(o + 8)),
            });
        }
        Ok(Self {
            compression: if compression >= 20.0 {
                compression
            } else {
                TDIGEST_DEFAULT_COMPRESSION
            },
            total_weight,
            min_val,
            max_val,
            neg_inf_count,
            pos_inf_count,
            nan_count,
            cents,
            buf: Vec::new(),
        })
    }
}

#[inline]
fn k1_scale(q: f64, compression: f64) -> f64 {
    let x = (2.0 * q - 1.0).clamp(-1.0, 1.0);
    (compression / (2.0 * core::f64::consts::PI)) * x.asin()
}
