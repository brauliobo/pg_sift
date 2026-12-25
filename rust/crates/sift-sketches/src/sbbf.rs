//! Split-Block Bloom Filter (`SBBF`) with 100% on-disk wire parity with
//! `src/core/sbbf.h`, `src/core/sbbf.c`, and `src/core/hash.h`.
//!
//! Layout:
//! - `nblocks` contiguous 32-byte blocks (`[u32; 8]` each, little-endian, 256 bits/block).
//! - Block selection: `(((hash >> 32) * nblocks) >> 32)` (multiply-shift, arbitrary `nblocks >= 1`).
//! - Word `j` bit: `1u32 << (((hash as u32).wrapping_mul(SBBF_SALT[j])) >> 27)`.

use sift_abi::bytes::u32_at;
use sift_abi::bytes::u64_at;
use sift_abi::hash::SIFT_FIB64;
use sift_abi::hash::fmix64;
use sift_abi::hash::fold64;
use sift_host::SiftError;

/// Bytes per split block (256 bits, matching `SIFT_SBBF_BLOCK_BYTES`).
pub const SBBF_BLOCK_BYTES: usize = 32;
/// Number of 32-bit words per split block.
pub const SBBF_WORDS_PER_BLOCK: usize = 8;
/// Default bits per distinct key (~1.2% FPR, matching `SIFT_SBBF_BPK`).
pub const SBBF_BPK: u32 = 10;
/// Lean bits per distinct key (~2.4% FPR, matching `SIFT_SBBF_BPK_LEAN`).
pub const SBBF_BPK_LEAN: u32 = 8;

/// Exact Parquet split-block multiplicative salts (matching `SIFT_SBBF_SALT`).
pub const SBBF_SALT: [u32; 8] = [
    0x47b6_137b,
    0x4497_4d91,
    0x8824_ad5b,
    0xa2b7_289d,
    0x7054_95c7,
    0x2df1_424b,
    0x9efc_4947,
    0x5c6b_fb31,
];

/// 64-bit SBBF key hash for a signed 64-bit integer (exact parity with `sift_sbbf_hash_i64`).
#[inline]
pub const fn hash_i64(v: i64) -> u64 {
    fmix64(v as u64)
}

/// 64-bit SBBF key hash for an arbitrary byte slice (exact parity with `sift_sbbf_hash_bytes`).
pub fn hash_bytes(bytes: &[u8]) -> u64 {
    let len = bytes.len();
    let mut h = SIFT_FIB64.wrapping_mul((len as u64).wrapping_add(1));
    let mut chunks = bytes.chunks_exact(8);
    for chunk in &mut chunks {
        let w = u64_at(chunk, 0);
        h = fold64(h, w);
    }
    let rem = chunks.remainder();
    if !rem.is_empty() {
        let mut tail = [0u8; 8];
        tail[..rem.len()].copy_from_slice(rem);
        h = fold64(h, u64::from_le_bytes(tail));
    }
    fmix64(h)
}

/// Selects the block index for `hash` in a filter of `nblocks` blocks
/// (exact parity with `sift_sbbf_block_of`).
#[inline]
pub const fn block_of(hash: u64, nblocks: u32) -> u32 {
    (((hash >> 32) * (nblocks as u64)) >> 32) as u32
}

/// Computes the single-bit word mask for word `j` (`0..8`) of `hash`
/// (exact parity with `sift_sbbf_bit`).
#[inline]
pub const fn bit_mask(hash: u64, j: usize) -> u32 {
    1u32 << ((hash as u32).wrapping_mul(SBBF_SALT[j]) >> 27)
}

/// Number of 256-bit blocks for `n_keys` distinct keys at `bits_per_key` bits each
/// (at least 1, capped at `u32::MAX`; exact parity with `sift_sbbf_blocks_for`).
pub fn blocks_for(n_keys: u64, bits_per_key: u32) -> u32 {
    let nb = (u128::from(n_keys) * u128::from(bits_per_key)).div_ceil(256);
    nb.clamp(1, u128::from(u32::MAX)) as u32
}

/// Alias matching `sift_sbbf_nblocks`.
#[inline]
pub fn nblocks(ndistinct: u32, bits_per_key: u32) -> u32 {
    blocks_for(u64::from(ndistinct), bits_per_key)
}

/// Natural log of `k!` (`lgamma(k + 1.0)`), exact for small `k` and Stirling/Lanczos
/// to full IEEE-754 double precision for all `k >= 0`.
fn ln_factorial(k: u32) -> f64 {
    if k <= 1 {
        return 0.0;
    }
    if k <= 20 {
        let mut prod = 1.0_f64;
        for i in 2..=k {
            prod *= f64::from(i);
        }
        return prod.ln();
    }
    // Stirling asymptotic series with Bernoulli terms through B_8:
    // accurate to < 1 ULP for all k > 20.
    let n = f64::from(k);
    let inv = 1.0 / n;
    let inv2 = inv * inv;
    let half_ln_2pi = 0.5 * core::f64::consts::TAU.ln();
    let series = inv
        * (1.0 / 12.0
            + inv2
                * (-1.0 / 360.0
                    + inv2 * (1.0 / 1260.0 + inv2 * (-1.0 / 1680.0 + inv2 * (1.0 / 1188.0)))));
    (n + 0.5) * n.ln() - n + half_ln_2pi + series
}

/// Expected false positive rate of a filter of `nblocks` blocks after `n_keys`
/// distinct keys, in `[0.0, 1.0]` (exact parity with `sift_sbbf_fpr`).
pub fn fpr(n_keys: u64, nblocks: u32) -> f64 {
    if n_keys == 0 {
        return 0.0;
    }
    if nblocks == 0 {
        return 1.0;
    }
    let lambda = (n_keys as f64) / f64::from(nblocks);
    let sd = lambda.sqrt();
    let lo = (lambda - 12.0 * sd - 20.0).max(0.0) as u32;
    let hi = (lambda + 12.0 * sd + 20.0) as u32;
    let ln_lambda = lambda.ln();
    let ln_31_32 = (-1.0_f64 / 32.0_f64).ln_1p();
    let mut sum = 0.0_f64;

    for k in lo..=hi {
        let kf = f64::from(k);
        let pk = (kf * ln_lambda - lambda - ln_factorial(k)).exp();
        let fill = 1.0 - (kf * ln_31_32).exp();
        let f2 = fill * fill;
        let f4 = f2 * f2;
        let fill8 = f4 * f4;
        sum += pk * fill8;
    }
    sum.min(1.0)
}

fn corrupt(msg: &'static str) -> SiftError {
    SiftError::CorruptData {
        msg: msg.to_owned(),
        detail: String::new(),
    }
}

fn invalid_param(msg: &'static str) -> SiftError {
    SiftError::InvalidParam {
        msg: msg.to_owned(),
    }
}

/// Owned Split-Block Bloom Filter.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Sbbf {
    blocks: Vec<[u32; SBBF_WORDS_PER_BLOCK]>,
}

impl Sbbf {
    /// Allocates a zeroed filter with exactly `nblocks` 256-bit blocks (`nblocks >= 1`).
    pub fn new(nblocks: u32) -> Result<Self, SiftError> {
        if nblocks == 0 {
            return Err(invalid_param("SBBF requires at least 1 block"));
        }
        Ok(Self {
            blocks: vec![[0u32; SBBF_WORDS_PER_BLOCK]; nblocks as usize],
        })
    }

    /// Allocates a zeroed filter sized for `n_keys` distinct keys at `bits_per_key`.
    pub fn with_capacity(n_keys: u64, bits_per_key: u32) -> Self {
        let nb = blocks_for(n_keys, bits_per_key);
        Self {
            blocks: vec![[0u32; SBBF_WORDS_PER_BLOCK]; nb as usize],
        }
    }

    /// Number of 256-bit blocks.
    #[inline]
    pub fn nblocks(&self) -> u32 {
        self.blocks.len() as u32
    }

    /// Serialized wire length in bytes (`nblocks * 32`).
    #[inline]
    pub fn byte_len(&self) -> usize {
        self.blocks.len() * SBBF_BLOCK_BYTES
    }

    /// Inserts a single 64-bit hash (exact parity with `sift_sbbf_insert_scalar`).
    #[inline]
    pub fn insert_hash(&mut self, hash: u64) {
        let idx = block_of(hash, self.nblocks()) as usize;
        let blk = &mut self.blocks[idx];
        for (j, word) in blk.iter_mut().enumerate() {
            *word |= bit_mask(hash, j);
        }
    }

    /// Probes a single 64-bit hash (exact parity with `sift_sbbf_probe_scalar`).
    #[inline]
    pub fn contains_hash(&self, hash: u64) -> bool {
        let idx = block_of(hash, self.nblocks()) as usize;
        let blk = &self.blocks[idx];
        for (j, &word) in blk.iter().enumerate() {
            if (word & bit_mask(hash, j)) == 0 {
                return false;
            }
        }
        true
    }

    /// Inserts a batch of 64-bit hashes.
    pub fn insert_batch(&mut self, hashes: &[u64]) {
        for &h in hashes {
            self.insert_hash(h);
        }
    }

    /// Probes a batch of 64-bit hashes, returning one `bool` per input hash.
    pub fn contains_batch(&self, hashes: &[u64]) -> Vec<bool> {
        hashes.iter().map(|&h| self.contains_hash(h)).collect()
    }

    /// Masked batch probe matching `sift_sbbf_probe_batch_at`:
    /// keeps bit `i` of `io_mask` set iff it was set and `hashes[i]` is present;
    /// clears bits `>= hashes.len()`. Returns the number of surviving set bits.
    pub fn probe_mask(&self, hashes: &[u64], io_mask: &mut [u64]) -> Result<usize, SiftError> {
        let n = hashes.len();
        let nw = n.div_ceil(64);
        if io_mask.len() < nw {
            return Err(invalid_param("io_mask too short for hashes batch"));
        }
        let mut left = 0usize;
        for (w, mask_word) in io_mask.iter_mut().take(nw).enumerate() {
            let rem = n & 63;
            let live = if w + 1 == nw && rem != 0 {
                *mask_word & ((1u64 << rem) - 1)
            } else {
                *mask_word
            };
            let mut hit = 0u64;
            let mut m = live;
            let base = w * 64;
            while m != 0 {
                let bit = m.trailing_zeros() as usize;
                if self.contains_hash(hashes[base + bit]) {
                    hit |= 1u64 << bit;
                }
                m &= m - 1;
            }
            *mask_word = hit;
            left += hit.count_ones() as usize;
        }
        Ok(left)
    }

    /// Returns `true` if any hash in `hashes` is present (`false` for empty slice),
    /// matching `sift_sbbf_probe_any`.
    pub fn probe_any(&self, hashes: &[u64]) -> bool {
        hashes.iter().any(|&h| self.contains_hash(h))
    }

    /// Returns `true` if every hash in `hashes` is present (`true` for empty slice),
    /// matching `sift_sbbf_probe_all`.
    pub fn probe_all(&self, hashes: &[u64]) -> bool {
        hashes.iter().all(|&h| self.contains_hash(h))
    }

    /// Bitwise-ORs another filter of identical block count into `self`.
    pub fn merge(&mut self, other: &Self) -> Result<(), SiftError> {
        if self.blocks.len() != other.blocks.len() {
            return Err(invalid_param(
                "cannot merge SBBF filters with different nblocks",
            ));
        }
        for (dst, src) in self.blocks.iter_mut().zip(other.blocks.iter()) {
            for (d, &s) in dst.iter_mut().zip(src.iter()) {
                *d |= s;
            }
        }
        Ok(())
    }

    /// Serializes the filter to little-endian wire bytes (`nblocks * 32` bytes).
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.byte_len());
        self.encode_into(&mut out);
        out
    }

    /// Appends the little-endian wire bytes to `out`.
    pub fn encode_into(&self, out: &mut Vec<u8>) {
        out.reserve(self.byte_len());
        for blk in &self.blocks {
            for &word in blk {
                out.extend_from_slice(&word.to_le_bytes());
            }
        }
    }

    /// Deserializes a filter from raw wire bytes (must be a non-empty multiple of 32 bytes).
    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        let nblocks = validate_wire_bytes(bytes)?;
        let mut blocks = Vec::with_capacity(nblocks as usize);
        for chunk in bytes.chunks_exact(SBBF_BLOCK_BYTES) {
            let mut blk = [0u32; SBBF_WORDS_PER_BLOCK];
            for (j, word) in blk.iter_mut().enumerate() {
                let o = j * 4;
                *word = u32_at(chunk, o);
            }
            blocks.push(blk);
        }
        Ok(Self { blocks })
    }
}

fn validate_wire_bytes(bytes: &[u8]) -> Result<u32, SiftError> {
    if bytes.is_empty() || !bytes.len().is_multiple_of(SBBF_BLOCK_BYTES) {
        return Err(corrupt(
            "SBBF wire payload must be a non-empty multiple of 32 bytes",
        ));
    }
    let nb = bytes.len() / SBBF_BLOCK_BYTES;
    u32::try_from(nb).map_err(|_| corrupt("SBBF block count exceeds u32::MAX"))
}

/// Zero-copy borrowed view over raw unaligned SBBF wire bytes (e.g. `SEC_SKIP_INDEX`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SbbfView<'a> {
    bytes: &'a [u8],
    nblocks: u32,
}

impl<'a> SbbfView<'a> {
    /// Wraps a raw SBBF wire byte slice after validating its length.
    pub fn from_bytes(bytes: &'a [u8]) -> Result<Self, SiftError> {
        let nblocks = validate_wire_bytes(bytes)?;
        Ok(Self { bytes, nblocks })
    }

    /// Number of 256-bit blocks.
    #[inline]
    pub const fn nblocks(&self) -> u32 {
        self.nblocks
    }

    /// Underlying wire bytes.
    #[inline]
    pub const fn as_bytes(&self) -> &'a [u8] {
        self.bytes
    }

    /// Probes a single 64-bit hash directly from the unaligned wire bytes.
    #[inline]
    pub fn contains_hash(&self, hash: u64) -> bool {
        let base = (block_of(hash, self.nblocks) as usize) * SBBF_BLOCK_BYTES;
        let blk = &self.bytes[base..base + SBBF_BLOCK_BYTES];
        for j in 0..SBBF_WORDS_PER_BLOCK {
            let o = j * 4;
            let w = u32_at(blk, o);
            if (w & bit_mask(hash, j)) == 0 {
                return false;
            }
        }
        true
    }

    /// Returns `true` if any hash in `hashes` is present.
    pub fn probe_any(&self, hashes: &[u64]) -> bool {
        hashes.iter().any(|&h| self.contains_hash(h))
    }

    /// Returns `true` if every hash in `hashes` is present.
    pub fn probe_all(&self, hashes: &[u64]) -> bool {
        hashes.iter().all(|&h| self.contains_hash(h))
    }
}
