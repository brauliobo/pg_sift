//! HyperLogLog sketch (`p = 14`, 16,384 registers) with 100% on-disk wire parity
//! with `src/col/hll.h` and `src/col/hll.c`.
//!
//! Wire format (little-endian):
//! - 8-byte header: `[form, p=14, 0, 0, n_nonzero (u32 LE)]`
//! - Canonical form rule:
//!   - Empty sketch (`n == 0`): encodes nothing (`None` / `false`).
//!   - `1..=4096` non-zero registers: `HLL_FORM_LIST (1)`, followed by `n` 3-byte LE
//!     entries `(reg << 6) | rank` in strictly ascending `reg` order (`rank in 1..=51`).
//!   - `4097..=16384` non-zero registers: `HLL_FORM_DENSE (2)`, followed by `12,288`
//!     bytes of 6-bit LSB-first packed registers (`16,384 * 6 / 8`).

use sift_abi::bytes::u32_at;
use sift_host::{Host, SiftError};

/// Precision parameter `p` (matching `SIFT_HLL_P`).
pub const HLL_P: u8 = 14;
/// Number of registers `m = 2^p = 16,384` (matching `SIFT_HLL_M`).
pub const HLL_M: usize = 1 << HLL_P;
/// Maximum non-zero registers stored in sparse list form (matching `SIFT_HLL_SPARSE`).
pub const HLL_SPARSE_LIMIT: usize = 4096;
/// Wire header length in bytes (matching `SIFT_HLL_HDR`).
pub const HLL_HDR_LEN: usize = 8;
/// Maximum rank value `65 - p = 51` (matching `SIFT_HLL_TOP_RANK`).
pub const HLL_TOP_RANK: u8 = 65 - HLL_P;
/// Stored form tag: sorted 3-byte sparse list (matching `SIFT_HLL_LIST`).
pub const HLL_FORM_LIST: u8 = 1;
/// Stored form tag: 6-bit packed dense registers (matching `SIFT_HLL_DENSE`).
pub const HLL_FORM_DENSE: u8 = 2;
/// Byte length of the 6-bit packed dense register payload (`16,384 * 6 / 8 = 12,288`).
pub const HLL_DENSE_PAYLOAD_LEN: usize = HLL_M * 6 / 8;
/// Total wire length of a dense HLL blob (`8 + 12,288 = 12,296`).
pub const HLL_DENSE_BLOB_LEN: usize = HLL_HDR_LEN + HLL_DENSE_PAYLOAD_LEN;

const LINEAR_CUTOVER: f64 = 3.5;
const INITIAL_SPARSE_CAP: usize = 32;
const MAX_SPARSE_CAP: usize = 2 * HLL_SPARSE_LIMIT;

#[inline]
const fn pack_ent(reg: u32, rank: u8) -> u32 {
    (reg << 6) | (rank as u32)
}

#[inline]
const fn pow2_neg(k: usize) -> f64 {
    // Exact IEEE-754 representation of ldexp(1.0, -k) for k in 0..=51.
    f64::from_bits((1023u64 - k as u64) << 52)
}

/// Computes the rounded HyperLogLog cardinality estimate from rank histogram `cnt`.
pub fn estimate_from_rank_counts(cnt: &[u32; HLL_TOP_RANK as usize + 1]) -> u64 {
    if cnt[0] as usize == HLL_M {
        return 0;
    }
    let m_f = HLL_M as f64;
    let mut sum = 0.0_f64;
    for (k, &c) in cnt.iter().enumerate() {
        sum += f64::from(c) * pow2_neg(k);
    }
    let mut est = (0.7213_f64 / (1.0_f64 + 1.079_f64 / m_f)) * m_f * m_f / sum;
    if cnt[0] > 0 {
        let lc = m_f * (m_f / f64::from(cnt[0])).ln();
        if lc <= LINEAR_CUTOVER * m_f {
            est = lc;
        }
    }
    est.round() as u64
}

fn compact_entries(entries: &mut Vec<u32>) {
    if entries.len() <= 1 {
        return;
    }
    entries.sort_unstable();
    let mut dst = 0usize;
    let len = entries.len();
    for i in 0..len {
        if i + 1 < len && (entries[i + 1] >> 6) == (entries[i] >> 6) {
            continue;
        }
        entries[dst] = entries[i];
        dst += 1;
    }
    entries.truncate(dst);
}

fn pack6(src: &[u8; HLL_M], dst: &mut [u8]) {
    debug_assert_eq!(dst.len(), HLL_DENSE_PAYLOAD_LEN);
    for (g, chunk) in src.chunks_exact(4).enumerate() {
        let v = u32::from(chunk[0])
            | (u32::from(chunk[1]) << 6)
            | (u32::from(chunk[2]) << 12)
            | (u32::from(chunk[3]) << 18);
        let o = g * 3;
        dst[o] = v as u8;
        dst[o + 1] = (v >> 8) as u8;
        dst[o + 2] = (v >> 16) as u8;
    }
}

#[inline]
fn unpack6_group(p: &[u8], g: usize) -> [u8; 4] {
    let o = g * 3;
    let v = u32::from(p[o]) | (u32::from(p[o + 1]) << 8) | (u32::from(p[o + 2]) << 16);
    [
        (v & 63) as u8,
        ((v >> 6) & 63) as u8,
        ((v >> 12) & 63) as u8,
        ((v >> 18) & 63) as u8,
    ]
}

fn corrupt(msg: &'static str) -> SiftError {
    SiftError::CorruptData {
        msg: msg.to_owned(),
        detail: String::new(),
    }
}

#[derive(Clone, Debug)]
enum Repr {
    Sparse {
        entries: Vec<u32>,
        cap_limit: usize,
        sorted_unique: bool,
    },
    Dense(Box<[u8; HLL_M]>),
}

/// HyperLogLog cardinality estimator (`p = 14`, 16,384 registers).
#[derive(Clone, Debug)]
pub struct Hll {
    repr: Repr,
}

impl Default for Hll {
    fn default() -> Self {
        Self::new()
    }
}

impl Hll {
    /// Creates an empty HLL sketch in sparse representation.
    pub fn new() -> Self {
        Self {
            repr: Repr::Sparse {
                entries: Vec::new(),
                cap_limit: 0,
                sorted_unique: true,
            },
        }
    }

    /// Returns `true` if no hashes have been inserted.
    pub fn is_empty(&self) -> bool {
        match &self.repr {
            Repr::Sparse { entries, .. } => entries.is_empty(),
            Repr::Dense(regs) => regs.iter().all(|&r| r == 0),
        }
    }

    /// Returns `true` if the internal representation is currently dense.
    pub fn is_dense(&self) -> bool {
        matches!(self.repr, Repr::Dense(_))
    }

    /// Inserts a 64-bit hash into the sketch (exact parity with `sift_hll_add`).
    pub fn add_hash(&mut self, hash: u64) {
        let reg = (hash >> (64 - u32::from(HLL_P))) as u32;
        let w = hash << HLL_P;
        let rank = if w != 0 {
            (w.leading_zeros() + 1) as u8
        } else {
            HLL_TOP_RANK
        };
        self.put(reg, rank);
    }

    fn densify(&mut self) {
        if matches!(self.repr, Repr::Dense(_)) {
            return;
        }
        let mut regs = Box::new([0u8; HLL_M]);
        if let Repr::Sparse { entries, .. } = &self.repr {
            for &e in entries {
                let reg = (e >> 6) as usize;
                let rank = (e & 63) as u8;
                if rank > regs[reg] {
                    regs[reg] = rank;
                }
            }
        }
        self.repr = Repr::Dense(regs);
    }

    fn put(&mut self, reg: u32, rank: u8) {
        debug_assert!((reg as usize) < HLL_M);
        debug_assert!((1..=HLL_TOP_RANK).contains(&rank));

        match &mut self.repr {
            Repr::Dense(regs) => {
                let idx = reg as usize;
                if rank > regs[idx] {
                    regs[idx] = rank;
                }
            }
            Repr::Sparse {
                entries,
                cap_limit,
                sorted_unique,
            } => {
                if entries.len() == *cap_limit {
                    if *cap_limit > 0 {
                        compact_entries(entries);
                        *sorted_unique = true;
                    }
                    if entries.len() > HLL_SPARSE_LIMIT {
                        self.densify();
                        if let Repr::Dense(regs) = &mut self.repr {
                            let idx = reg as usize;
                            if rank > regs[idx] {
                                regs[idx] = rank;
                            }
                        }
                        return;
                    }
                    if entries.len() >= *cap_limit / 2 {
                        *cap_limit = if *cap_limit == 0 {
                            INITIAL_SPARSE_CAP
                        } else {
                            (*cap_limit * 2).min(MAX_SPARSE_CAP)
                        };
                        if entries.capacity() < *cap_limit {
                            entries.reserve(*cap_limit - entries.len());
                        }
                    }
                }
                let ent = pack_ent(reg, rank);
                if let Some(&last) = entries.last()
                    && (ent >> 6) <= (last >> 6)
                {
                    *sorted_unique = false;
                }
                entries.push(ent);
            }
        }
    }

    /// Merges another `Hll` into `self` (exact parity with `sift_hll_merge`).
    pub fn merge(&mut self, other: &Self) {
        match &other.repr {
            Repr::Dense(other_regs) => {
                self.densify();
                if let Repr::Dense(regs) = &mut self.repr {
                    for (dst, &src) in regs.iter_mut().zip(other_regs.iter()) {
                        if src > *dst {
                            *dst = src;
                        }
                    }
                }
            }
            Repr::Sparse { entries, .. } => {
                for &e in entries {
                    self.put(e >> 6, (e & 63) as u8);
                }
            }
        }
    }

    /// Validates and merges a wire-encoded HLL blob into `self`
    /// (exact parity with `sift_hll_check` + `sift_hll_merge_blob`).
    ///
    /// Leaves `self` completely unchanged if `blob` is malformed.
    pub fn merge_blob(&mut self, blob: &[u8]) -> Result<(), SiftError> {
        Self::check_blob(blob)?;
        let n = u32_at(blob, 4) as usize;
        if blob[0] == HLL_FORM_LIST {
            for i in 0..n {
                let off = HLL_HDR_LEN + 3 * i;
                let e = u32::from(blob[off])
                    | (u32::from(blob[off + 1]) << 8)
                    | (u32::from(blob[off + 2]) << 16);
                self.put(e >> 6, (e & 63) as u8);
            }
            return Ok(());
        }
        self.densify();
        if let Repr::Dense(regs) = &mut self.repr {
            let payload = &blob[HLL_HDR_LEN..];
            for (g, dst_chunk) in regs.chunks_exact_mut(4).enumerate() {
                let unpacked = unpack6_group(payload, g);
                for (d, &s) in dst_chunk.iter_mut().zip(unpacked.iter()) {
                    if s > *d {
                        *d = s;
                    }
                }
            }
        }
        Ok(())
    }

    /// Estimates distinct cardinality using linear counting cutover (`3.5 * m`)
    /// and bias-corrected harmonic mean, rounded via half-away-from-zero
    /// (exact parity with `sift_hll_estimate`).
    pub fn estimate(&self) -> u64 {
        let mut cnt = [0u32; HLL_TOP_RANK as usize + 1];
        let m_f = HLL_M as f64;

        match &self.repr {
            Repr::Dense(regs) => {
                let zeros = regs.iter().filter(|&&r| r == 0).count();
                if zeros == HLL_M {
                    return 0;
                }
                if zeros > 0 {
                    let lc = m_f * (m_f / (zeros as f64)).ln();
                    if lc <= LINEAR_CUTOVER * m_f {
                        return lc.round() as u64;
                    }
                }
                for &r in regs.iter() {
                    cnt[r as usize] += 1;
                }
            }
            Repr::Sparse {
                entries,
                sorted_unique,
                ..
            } => {
                if entries.is_empty() {
                    return 0;
                }
                if *sorted_unique {
                    cnt[0] = (HLL_M - entries.len()) as u32;
                    for &e in entries {
                        cnt[(e & 63) as usize] += 1;
                    }
                } else {
                    let mut tmp = entries.clone();
                    compact_entries(&mut tmp);
                    cnt[0] = (HLL_M - tmp.len()) as u32;
                    for &e in &tmp {
                        cnt[(e & 63) as usize] += 1;
                    }
                }
            }
        }

        estimate_from_rank_counts(&cnt)
    }

    /// Encodes the sketch in canonical wire format (exact parity with `sift_hll_encode`).
    ///
    /// Returns `None` for an empty sketch.
    pub fn encode(&self) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        if self.encode_into(&mut out) {
            Some(out)
        } else {
            None
        }
    }

    /// Appends the canonical wire format to `out`. Returns `false` (and appends nothing)
    /// when the sketch is empty.
    pub fn encode_into(&self, out: &mut Vec<u8>) -> bool {
        match &self.repr {
            Repr::Sparse {
                entries,
                sorted_unique,
                ..
            } => {
                if entries.is_empty() {
                    return false;
                }
                let compacted;
                let sorted: &[u32] = if *sorted_unique {
                    entries
                } else {
                    let mut tmp = entries.clone();
                    compact_entries(&mut tmp);
                    compacted = tmp;
                    &compacted
                };
                let n = sorted.len();
                if n == 0 {
                    return false;
                }
                if n <= HLL_SPARSE_LIMIT {
                    write_list_header(out, n as u32);
                    out.reserve(n * 3);
                    for &e in sorted {
                        out.push(e as u8);
                        out.push((e >> 8) as u8);
                        out.push((e >> 16) as u8);
                    }
                    true
                } else {
                    let mut regs = Box::new([0u8; HLL_M]);
                    for &e in sorted {
                        regs[(e >> 6) as usize] = (e & 63) as u8;
                    }
                    write_dense_blob(out, &regs, n as u32);
                    true
                }
            }
            Repr::Dense(regs) => {
                let zeros = regs.iter().filter(|&&r| r == 0).count();
                let n = HLL_M - zeros;
                if n == 0 {
                    return false;
                }
                if n <= HLL_SPARSE_LIMIT {
                    write_list_header(out, n as u32);
                    out.reserve(n * 3);
                    for (reg, &rank) in regs.iter().enumerate() {
                        if rank != 0 {
                            let e = pack_ent(reg as u32, rank);
                            out.push(e as u8);
                            out.push((e >> 8) as u8);
                            out.push((e >> 16) as u8);
                        }
                    }
                } else {
                    write_dense_blob(out, regs, n as u32);
                }
                true
            }
        }
    }

    /// Strictly validates an untrusted HLL wire blob (exact parity with `sift_hll_check`).
    pub fn check_blob(blob: &[u8]) -> Result<(), SiftError> {
        if blob.len() < HLL_HDR_LEN {
            return Err(corrupt("HLL blob shorter than 8-byte header"));
        }
        if blob[1] != HLL_P || blob[2] != 0 || blob[3] != 0 {
            return Err(corrupt(
                "HLL blob has invalid precision or non-zero header padding",
            ));
        }
        let n = u32_at(blob, 4) as usize;
        match blob[0] {
            HLL_FORM_LIST => {
                if !(1..=HLL_SPARSE_LIMIT).contains(&n) {
                    return Err(corrupt("HLL list blob count out of canonical range"));
                }
                if blob.len() != HLL_HDR_LEN + 3 * n {
                    return Err(corrupt("HLL list blob length does not match entry count"));
                }
                let mut prev: i64 = -1;
                for i in 0..n {
                    let off = HLL_HDR_LEN + 3 * i;
                    let e = u32::from(blob[off])
                        | (u32::from(blob[off + 1]) << 8)
                        | (u32::from(blob[off + 2]) << 16);
                    let rank = e & 63;
                    let reg = e >> 6;
                    if (e >> 20) != 0
                        || i64::from(reg) <= prev
                        || rank < 1
                        || rank > u32::from(HLL_TOP_RANK)
                    {
                        return Err(corrupt("HLL list entry invalid or not strictly ascending"));
                    }
                    prev = i64::from(reg);
                }
                Ok(())
            }
            HLL_FORM_DENSE => {
                if n <= HLL_SPARSE_LIMIT || n > HLL_M {
                    return Err(corrupt("HLL dense blob count out of canonical range"));
                }
                if blob.len() != HLL_DENSE_BLOB_LEN {
                    return Err(corrupt("HLL dense blob length mismatch"));
                }
                let payload = &blob[HLL_HDR_LEN..];
                let mut set = 0usize;
                for g in 0..(HLL_M / 4) {
                    let unpacked = unpack6_group(payload, g);
                    for v in unpacked {
                        if v > HLL_TOP_RANK {
                            return Err(corrupt("HLL dense register rank exceeds top rank"));
                        }
                        set += usize::from(v != 0);
                    }
                }
                if set != n {
                    return Err(corrupt("HLL dense non-zero count does not match header"));
                }
                Ok(())
            }
            _ => Err(corrupt("HLL blob has unknown form tag")),
        }
    }

    /// Decodes a wire-encoded HLL blob after strict validation.
    pub fn decode(blob: &[u8]) -> Result<Self, SiftError> {
        Self::check_blob(blob)?;
        let n = u32_at(blob, 4) as usize;
        if blob[0] == HLL_FORM_LIST {
            let mut entries = Vec::with_capacity(n);
            for i in 0..n {
                let off = HLL_HDR_LEN + 3 * i;
                let e = u32::from(blob[off])
                    | (u32::from(blob[off + 1]) << 8)
                    | (u32::from(blob[off + 2]) << 16);
                entries.push(e);
            }
            let cap_limit = entries
                .len()
                .next_power_of_two()
                .clamp(INITIAL_SPARSE_CAP, MAX_SPARSE_CAP);
            Ok(Self {
                repr: Repr::Sparse {
                    entries,
                    cap_limit,
                    sorted_unique: true,
                },
            })
        } else {
            let mut regs = Box::new([0u8; HLL_M]);
            let payload = &blob[HLL_HDR_LEN..];
            for (g, dst_chunk) in regs.chunks_exact_mut(4).enumerate() {
                dst_chunk.copy_from_slice(&unpack6_group(payload, g));
            }
            Ok(Self {
                repr: Repr::Dense(regs),
            })
        }
    }
}

fn write_list_header(out: &mut Vec<u8>, n: u32) {
    let mut hdr = [0u8; HLL_HDR_LEN];
    hdr[0] = HLL_FORM_LIST;
    hdr[1] = HLL_P;
    hdr[4..8].copy_from_slice(&n.to_le_bytes());
    out.extend_from_slice(&hdr);
}

fn write_dense_blob(out: &mut Vec<u8>, regs: &[u8; HLL_M], n: u32) {
    let mut hdr = [0u8; HLL_HDR_LEN];
    hdr[0] = HLL_FORM_DENSE;
    hdr[1] = HLL_P;
    hdr[4..8].copy_from_slice(&n.to_le_bytes());
    out.reserve(HLL_DENSE_BLOB_LEN);
    out.extend_from_slice(&hdr);
    let start = out.len();
    out.resize(start + HLL_DENSE_PAYLOAD_LEN, 0);
    pack6(regs, &mut out[start..start + HLL_DENSE_PAYLOAD_LEN]);
}

/// Hashes a 32-bit integer using the host's extended hash (seed 0),
/// matching `sift_hll_hash_i32`.
pub fn hash_i32<H: Host>(host: &H, v: i32) -> u64 {
    host.hash_u32_ext(v as u32, 0)
}

/// Hashes a 64-bit integer using PostgreSQL's cross-type int4/int8 folding
/// (seed 0), matching `sift_hll_hash_i64`.
pub fn hash_i64<H: Host>(host: &H, v: i64) -> u64 {
    let lo = v as u32;
    let hi = (v >> 32) as u32;
    let folded = lo ^ if v >= 0 { hi } else { !hi };
    host.hash_u32_ext(folded, 0)
}

/// Hashes a byte slice using the host's extended hash (seed 0),
/// matching `sift_hll_hash_bytes`.
pub fn hash_bytes<H: Host>(host: &H, bytes: &[u8]) -> u64 {
    host.hash_bytes_ext(bytes, 0)
}
