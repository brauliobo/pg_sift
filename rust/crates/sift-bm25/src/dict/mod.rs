//! Per-segment term dictionary: 32-term front-coded blocks (`DICT`), block index (`DICTIDX`
//! 16B `SiftDictIdx` / 24B `SiftDictIdx64`), root prefix array, and Format 2.1 `FST1` trailer.
//!
//! Matches `src/bm25/dict/{dict.h,int.h,write.c,dict.c}` byte-for-byte.

pub mod block;
pub mod driver;
pub mod fst;
pub mod nfa;

pub const SIFT_DICT_BLOCK: usize = 32;
pub(crate) const SIFT_DICT_ROOT_FANOUT: usize = 256;
pub(crate) const SIFT_INLINE_MAX: usize = 2;

pub(crate) const SIFT_DICT_PACKED: u8 = 0x80;
pub(crate) const SIFT_DICT_POS2: u8 = 0x40;

pub const SIFT_TERM_SPARSE: u8 = 0x01;
pub const SIFT_TERM_INLINE: u8 = 0x02;
pub const SIFT_TERM_ALL_TF1: u8 = 0x04;
pub const SIFT_TERM_POS: u8 = 0x08;
pub(crate) const SIFT_TERM_POS2: u8 = 0x10;
pub(crate) const SIFT_TERM_BMW128: u8 = 0x20;
pub(crate) const SIFT_TERM_POS64: u8 = 0x40;
pub(crate) const SIFT_TERM_FMT11: u8 = 0x80;

/// Packs an inline key for FMT3+ `SIFT_DICT_PACKED` blocks (`sift_dict_pack_key`).
#[inline]
pub(crate) const fn dict_pack_key(k: u64) -> u64 {
    ((k >> 16) << 9) | ((k & 0xFFFF) - 1)
}

/// Unpacks an inline key from FMT3+ `SIFT_DICT_PACKED` blocks (`sift_dict_unpack_key`).
#[inline]
pub(crate) const fn dict_unpack_key(v: u64) -> u64 {
    ((v >> 9) << 16) | ((v & 511) + 1)
}

/// Big-endian 8-byte prefix of `s`, zero-padded (`prefix8` in `bm25/dict/int.h`).
#[inline]
pub(crate) fn prefix8(s: &[u8]) -> u64 {
    let mut p = 0u64;
    for i in 0..8 {
        let b = if i < s.len() { s[i] } else { 0 };
        p = (p << 8) | u64::from(b);
    }
    p
}
