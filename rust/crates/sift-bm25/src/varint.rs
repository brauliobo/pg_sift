//! Portable LEB128 varints, zigzag encoding, 24-bit helpers, and stable Sift hashes.
//!
//! Matches `src/core/varint.h`, `src/core/cpu.h`, `src/bm25/analyze/analyze.c`,
//! `src/bm25/posting/posting.h`, and `src/core/f1/live/live.c` bit-for-bit.

use sift_abi::varint::get_varint_upto;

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
pub use sift_abi::varint::get_varint_u32;

/// Encodes a 24-bit unsigned integer in little-endian (`sift_put_u24`).
#[inline]
pub const fn put_u24(v: u32) -> [u8; 3] {
    [(v & 0xFF) as u8, ((v >> 8) & 0xFF) as u8, ((v >> 16) & 0xFF) as u8]
}

/// Decodes a 24-bit unsigned integer in little-endian (`sift_get_u24`).
#[inline]
pub const fn get_u24(src: [u8; 3]) -> u32 {
    (src[0] as u32) | ((src[1] as u32) << 8) | ((src[2] as u32) << 16)
}

pub use sift_abi::bytes::fnv1a_32;
pub use sift_abi::hash::{term_hash, term_hash64};

/// 64-bit FNV-1a hash of `data`.
pub use sift_abi::hash::fnv1a_64;
/// 64-bit FNV-1a hash used for long-term hashing and FST state registry.
pub(crate) use sift_abi::hash::{FNV1A_64_INIT, fnv1a_64_update};

/// Aligns `x` up to a multiple of 4 (`ALIGN4`).
#[inline]
pub const fn align4(x: u64) -> u64 {
    (x + 3) & !3
}
