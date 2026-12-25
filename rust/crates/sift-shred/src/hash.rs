//! Hash and CRC-32C primitives matching C `src/core/hash.h`,
//! `src/bm25/analyze/analyze.c`, and PostgreSQL `pg_crc32c`.

use sift_abi::hash::{SIFT_FIB64, SIFT_XXP64_2, SIFT_XXP64_5, fmix64};
pub const SIFT_XXP64_1: u64 = 0x9E37_79B1_85EB_CA87;

/// Fibonacci hashing (`sift_fib64` in `src/core/hash.h`).
#[inline]
pub const fn sift_fib64(x: u64) -> u64 {
    x.wrapping_mul(SIFT_FIB64)
}

#[inline]
fn load_le_u64(chunk: &[u8]) -> u64 {
    let mut buf = [0u8; 8];
    buf.copy_from_slice(&chunk[..8]);
    u64::from_le_bytes(buf)
}

#[inline]
fn load_le_u32(chunk: &[u8]) -> u64 {
    let mut buf = [0u8; 4];
    buf.copy_from_slice(&chunk[..4]);
    u64::from(u32::from_le_bytes(buf))
}

#[inline]
fn load_tail(tail: &[u8]) -> u64 {
    let n = tail.len();
    if n >= 4 {
        let lo = load_le_u32(&tail[..4]);
        let hi = load_le_u32(&tail[n - 4..n]);
        lo | (hi << (8 * (n - 4)))
    } else {
        u64::from(tail[0])
            | (u64::from(tail[n / 2]) << (8 * (n / 2)))
            | (u64::from(tail[n - 1]) << (8 * (n - 1)))
    }
}

#[inline]
const fn mix_lane(h: u64, w: u64) -> u64 {
    let h = h.wrapping_add(w.wrapping_mul(SIFT_XXP64_2));
    h.rotate_left(31).wrapping_mul(SIFT_XXP64_1)
}

/// 64-bit term/spec fingerprint hash matching `sift_term_hash64` in
/// `src/bm25/analyze/analyze.c`.
pub fn sift_term_hash64(data: &[u8]) -> u64 {
    let mut h = SIFT_XXP64_5 ^ (data.len() as u64).wrapping_mul(SIFT_XXP64_1);
    let mut chunks = data.chunks_exact(8);
    for chunk in &mut chunks {
        h = mix_lane(h, load_le_u64(chunk));
    }
    let rem = chunks.remainder();
    if !rem.is_empty() {
        h = mix_lane(h, load_tail(rem));
    }
    fmix64(h)
}

/// 32-bit term hash matching `sift_term_hash` in `src/bm25/analyze/analyze.c`.
#[inline]
pub fn sift_term_hash(data: &[u8]) -> u32 {
    (sift_term_hash64(data) >> 32) as u32
}

/// Computes CRC-32C (Castagnoli) matching PostgreSQL `INIT_CRC32C`/`COMP_CRC32C`/`FIN_CRC32C`.
pub use sift_abi::hash::crc32c;

/// MurmurHash3 64-bit finalizer (`sift_fmix64` in `src/core/hash.h`).
pub use sift_abi::hash::fmix64 as sift_fmix64;
