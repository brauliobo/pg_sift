//! Deterministic hashing, bit-slicing, and key canonicalization primitives.
//!
//! Matches `src/agg/kern/hash.c`, `src/agg/kern/kern.h`, and `src/agg/distinct/u64.h`:
//! - Hash bits `0..31`: initial probe group index
//! - Hash bits `48..54`: 7-bit SwissTable salt (`0x80 | ((h >> 48) & 0x7F)`)
//! - Hash bits `56..63`: 8-bit radix partition (`h >> (64 - bits)`)

use sift_abi::bytes::u64_at;
use sift_abi::hash::fmix64;
use sift_simd::agg::{crc32c_update, hash1 as simd_hash1};

const HASH_S0: u32 = 0x9E37_79B9;
const HASH_S1: u32 = 0x85EB_CA6B;
const HASH_S2: u32 = 0xC2B2_AE35;
const FIB64: u64 = 0x9E37_79B9_7F4A_7C15;
const DU64_MIX_MUL: u64 = 0xD6E8_FEB8_6659_FD93;
const F8_CANON_NAN_BITS: u64 = 0x7FF8_0000_0000_0000;

/// Single-value 64-bit hash mixer matching `sift_aggk_hash1`.
#[inline]
pub const fn hash1(x: u64) -> u64 {
    simd_hash1(x)
}

/// Level-salted 64-bit hash remix for recursive spill partitioning.
#[inline]
pub const fn remix_level(hash: u64, depth: u32) -> u64 {
    fmix64(hash.wrapping_add((depth as u64).wrapping_mul(FIB64)))
}

/// Extracts the 7-bit SwissTable salt with high bit set (`0x80..=0xFF`).
///
/// Mirrors `SIFT_HASH_SALT(h)` in `src/agg/kern/kern.h`.
#[inline]
pub const fn hash_salt(h: u64) -> u8 {
    0x80 | (((h >> 48) & 0x7F) as u8)
}

/// Extracts the top `bits` radix partition index (`bits` in `1..=32`).
///
/// Mirrors `SIFT_HASH_RADIX(h, bits)` in `src/agg/kern/kern.h`.
#[inline]
pub const fn hash_radix(h: u64, bits: u32) -> usize {
    if bits == 0 {
        return 0;
    }
    let shift = 64u32.saturating_sub(bits);
    (h >> shift) as usize
}

/// Distinct-u64 mixer matching `sift_du64_mix` in `src/agg/distinct/u64.h`.
#[inline]
pub const fn du64_mix(mut x: u64) -> u64 {
    x ^= x >> 32;
    x = x.wrapping_mul(DU64_MIX_MUL);
    x ^= x >> 32;
    x = x.wrapping_mul(DU64_MIX_MUL);
    x ^ (x >> 32)
}

/// Distinct `(gid, val)` pair hash matching `sift_du64_pair_hash`.
#[inline]
pub const fn du64_pair_hash(val: u64, gid: u32) -> u64 {
    du64_mix(val ^ ((gid as u64).wrapping_add(1).wrapping_mul(FIB64)))
}

/// Canonical `f64` bit representation where `-0.0 == +0.0` and all NaNs map to a single quiet NaN.
#[inline]
pub const fn canon_f64_bits(v: f64) -> u64 {
    if v.is_nan() {
        F8_CANON_NAN_BITS
    } else if v == 0.0 {
        0
    } else {
        v.to_bits()
    }
}

#[inline]
fn word_at(bytes: &[u8]) -> u64 {
    let mut buf = [0u8; 8];
    let take = bytes.len().min(8);
    buf[..take].copy_from_slice(&bytes[..take]);
    u64::from_le_bytes(buf)
}

#[inline]
fn crc32c_u64(crc: u32, w: u64) -> u32 {
    crc32c_update(crc, &w.to_le_bytes())
}

#[inline]
fn hash_core(w0: u64, mut rest: &[u8], total: u32) -> u64 {
    let mut c0 = crc32c_u64(HASH_S0, w0);
    let mut c1 = HASH_S1;
    let mut c2 = HASH_S2;

    while rest.len() >= 24 {
        let a = u64_at(rest, 0);
        let b = u64_at(rest, 8);
        let c = u64_at(rest, 16);
        c1 = crc32c_u64(c1, a);
        c2 = crc32c_u64(c2, b);
        c0 = crc32c_u64(c0, c);
        rest = &rest[24..];
    }
    if !rest.is_empty() {
        c1 = crc32c_u64(c1, word_at(rest));
    }
    if rest.len() > 8 {
        c2 = crc32c_u64(c2, word_at(&rest[8..]));
    }
    if rest.len() > 16 {
        c0 = crc32c_u64(c0, word_at(&rest[16..]));
    }
    let combined =
        (((c1 as u64) << 32) | (c0 as u64)) ^ (c2 as u64).wrapping_mul(FIB64) ^ (total as u64);
    hash1(combined)
}

/// Deterministic 3-lane CRC32C byte hash matching `sift_aggk_hash_bytes` in `src/agg/kern/hash.c`.
///
/// Produces identical output under `scalar`, SSE4.2, and ARM CRC32 dispatch modes.
#[inline]
pub fn hash_bytes(bytes: &[u8]) -> u64 {
    let total = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
    let w0 = word_at(bytes);
    let rest = if bytes.len() > 8 { &bytes[8..] } else { &[] };
    hash_core(w0, rest, total)
}

/// Deterministic length-prefixed byte hash matching `sift_aggk_hash_lenpfx`.
///
/// Hashes `[len as u32 LE][bytes]` without copying `bytes`.
#[inline]
pub fn hash_lenpfx(bytes: &[u8]) -> u64 {
    let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
    let prefix_len = bytes.len().min(4);
    let w0 = (len as u64) | (word_at(&bytes[..prefix_len]) << 32);
    let rest = if bytes.len() > 4 { &bytes[4..] } else { &[] };
    hash_core(w0, rest, len.saturating_add(4))
}

/// Hashes a wide key (`bytes`, `nulls`) matching `sift_aggk_hash_wide_batch`.
#[inline]
pub fn hash_wide_key(bytes: &[u8], nulls: u64) -> u64 {
    hash1(hash_bytes(bytes) ^ nulls)
}

/// Hashes a 16-byte inline key (`[u64; 2]`) matching `hash_i64` mixed across two lanes.
#[inline]
pub const fn hash_inline_key(k0: u64, k1: u64) -> u64 {
    let h0 = hash1(k0);
    hash1(h0.rotate_left(5) ^ k1)
}
