//! Portable LEB128 varints, zigzag encoding, 24-bit helpers, and stable Sift hashes.
//!
//! Matches `src/core/varint.h`, `src/core/hash.h`, `src/bm25/analyze/analyze.c`,
//! `src/bm25/posting/posting.h`, and `src/core/f1/live/live.c` bit-for-bit.

use sift_abi::hash::fmix64;
const K1: u64 = 0x9E37_79B1_85EB_CA87;
const K2: u64 = 0xC2B2_AE3D_27D4_EB4F;
const K3: u64 = 0x27D4_EB2F_1656_67C5;

/// Reads an LEB128 varint of up to `maxshift` bits (matches `sift_get_varint_upto`).
/// Returns `(value, bytes_consumed)` or `None` on truncation/overflow.
#[inline]
pub(crate) fn get_varint_upto(src: &[u8], maxshift: u32) -> Option<(u64, usize)> {
    let mut x = 0u64;
    let mut s = 0u32;
    let mut i = 0usize;
    while i < src.len() && s < maxshift {
        let b = src[i];
        x |= u64::from(b & 0x7F) << s;
        i += 1;
        if (b & 0x80) == 0 {
            return Some((x, i));
        }
        s += 7;
    }
    None
}

/// Reads an unsigned LEB128 varint of at most 63 bits (`sift_get_varint_n`).
#[inline]
pub(crate) fn get_varint_n(src: &[u8]) -> Option<(u64, usize)> {
    get_varint_upto(src, 63)
}

/// Reads an unsigned LEB128 varint of up to 64 bits (`sift_get_varint64_n`).
#[inline]
pub fn get_varint64_n(src: &[u8]) -> Option<(u64, usize)> {
    get_varint_upto(src, 64)
}

/// Reads a 32-bit LEB128 varint (at most 5 bytes, value <= `u32::MAX`).
#[inline]
pub fn get_varint_u32(src: &[u8]) -> Option<(u32, usize)> {
    let (v, used) = get_varint64_n(src)?;
    let v32 = u32::try_from(v).ok()?;
    Some((v32, used))
}

/// Encodes a 24-bit unsigned integer in little-endian (`sift_put_u24`).
#[inline]
pub const fn put_u24(v: u32) -> [u8; 3] {
    [
        (v & 0xFF) as u8,
        ((v >> 8) & 0xFF) as u8,
        ((v >> 16) & 0xFF) as u8,
    ]
}

/// Decodes a 24-bit unsigned integer in little-endian (`sift_get_u24`).
#[inline]
pub const fn get_u24(src: [u8; 3]) -> u32 {
    (src[0] as u32) | ((src[1] as u32) << 8) | ((src[2] as u32) << 16)
}

#[inline]
fn load_le4(p: &[u8]) -> u64 {
    u64::from(u32::from_le_bytes([p[0], p[1], p[2], p[3]]))
}

#[inline]
fn load_le8(p: &[u8]) -> u64 {
    u64::from_le_bytes([p[0], p[1], p[2], p[3], p[4], p[5], p[6], p[7]])
}

#[inline]
fn load_tail(p: &[u8]) -> u64 {
    let n = p.len();
    if n >= 4 {
        load_le4(p) | (load_le4(&p[n - 4..]) << (8 * (n - 4)))
    } else {
        u64::from(p[0])
            | (u64::from(p[n / 2]) << (8 * (n / 2)))
            | (u64::from(p[n - 1]) << (8 * (n - 1)))
    }
}

#[inline]
const fn mix_lane(h: u64, w: u64) -> u64 {
    let h = h.wrapping_add(w.wrapping_mul(K2));
    h.rotate_left(31).wrapping_mul(K1)
}

/// Stable 64-bit term hash matching `sift_term_hash64` in `src/bm25/analyze/analyze.c`.
#[inline]
pub fn term_hash64(term: &[u8]) -> u64 {
    let mut h = K3 ^ (term.len() as u64).wrapping_mul(K1);
    let mut rest = term;
    while rest.len() >= 8 {
        h = mix_lane(h, load_le8(rest));
        rest = &rest[8..];
    }
    if !rest.is_empty() {
        h = mix_lane(h, load_tail(rest));
    }
    fmix64(h)
}

/// Stable 32-bit term hash (high 32 bits of [`term_hash64`]), matching `sift_term_hash`.
#[inline]
pub fn term_hash(term: &[u8]) -> u32 {
    (term_hash64(term) >> 32) as u32
}

/// 32-bit FNV-1a checksum matching `sift_live2_bounds_checksum` in `src/core/f1/live/live.c`.
#[inline]
pub fn fnv1a_32(data: &[u8]) -> u32 {
    let mut h: u32 = 2_166_136_261;
    for &b in data {
        h ^= u32::from(b);
        h = h.wrapping_mul(16_777_619);
    }
    h
}

/// 64-bit FNV-1a hash used for long-term hashing and FST state registry.
#[inline]
pub(crate) fn fnv1a_64_update(mut h: u64, data: &[u8]) -> u64 {
    for &b in data {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
    }
    h
}

/// 64-bit FNV-1a offset basis.
pub(crate) const FNV1A_64_INIT: u64 = 0xCBF2_9CE4_8422_2325;

/// 64-bit FNV-1a hash of `data`.
#[inline]
pub(crate) fn fnv1a_64(data: &[u8]) -> u64 {
    fnv1a_64_update(FNV1A_64_INIT, data)
}

/// Aligns `x` up to a multiple of 4 (`ALIGN4`).
#[inline]
pub const fn align4(x: u64) -> u64 {
    (x + 3) & !3
}
