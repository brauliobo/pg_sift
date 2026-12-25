//! Per-segment term dictionary: 32-term front-coded blocks (`DICT`), block index (`DICTIDX`
//! 16B `SiftDictIdx` / 24B `SiftDictIdx64`), root prefix array, and Format 2.1 `FST1` trailer.
//!
//! Matches `src/bm25/dict/{dict.h,int.h,write.c,dict.c}` byte-for-byte.

pub mod block;
pub mod driver;
pub mod fst;
pub mod nfa;
pub mod reader;
pub mod writer;

pub use reader::DictMeta;
pub use writer::DictWriter;

pub const SIFT_DICT_BLOCK: usize = 32;
pub const SIFT_DICT_BLOCK_MAX_BYTES: usize = u16::MAX as usize;
pub const SIFT_DICT_ROOT_FANOUT: usize = 256;
pub const SIFT_INLINE_MAX: usize = 2;
pub const SIFT_INLINE_POS_MAX: usize = 256;

pub const SIFT_DICT_PACKED: u8 = 0x80;
pub const SIFT_DICT_POS2: u8 = 0x40;

pub const SIFT_TERM_SPARSE: u8 = 0x01;
pub const SIFT_TERM_INLINE: u8 = 0x02;
pub const SIFT_TERM_ALL_TF1: u8 = 0x04;
pub const SIFT_TERM_POS: u8 = 0x08;
pub const SIFT_TERM_POS2: u8 = 0x10;
pub const SIFT_TERM_BMW128: u8 = 0x20;
pub const SIFT_TERM_POS64: u8 = 0x40;
pub const SIFT_TERM_FMT11: u8 = 0x80;

/// Packs an inline key for FMT3+ `SIFT_DICT_PACKED` blocks (`sift_dict_pack_key`).
#[inline]
pub const fn dict_pack_key(k: u64) -> u64 {
    ((k >> 16) << 9) | ((k & 0xFFFF) - 1)
}

/// Unpacks an inline key from FMT3+ `SIFT_DICT_PACKED` blocks (`sift_dict_unpack_key`).
#[inline]
pub const fn dict_unpack_key(v: u64) -> u64 {
    ((v >> 9) << 16) | ((v & 511) + 1)
}

/// Big-endian 8-byte prefix of `s`, zero-padded (`prefix8` in `bm25/dict/int.h`).
#[inline]
pub fn prefix8(s: &[u8]) -> u64 {
    let mut p = 0u64;
    for i in 0..8 {
        let b = if i < s.len() { s[i] } else { 0 };
        p = (p << 8) | u64::from(b);
    }
    p
}

/// Smallest byte string strictly above every byte string starting with `s`, or `None`
/// when `s` is all `0xFF` bytes (`successor` in `bm25/dict/dict.c`).
pub fn prefix_successor(s: &[u8]) -> Option<Vec<u8>> {
    let mut r = s.to_vec();
    while let Some(last) = r.last_mut() {
        if *last < 0xFF {
            *last += 1;
            return Some(r);
        }
        r.pop();
    }
    None
}

/// Dictionary metadata for a single term (`SiftTermInfo`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TermInfo {
    pub df: u32,
    pub ldf: u32,
    pub post_off: u64,
    pub post_len: u64,
    pub codec_len: u64,
    pub nnib: u32,
    pub pos_len: u64,
    pub inline_pos: Vec<u8>,
    pub inline_keys: [u64; SIFT_INLINE_MAX],
    pub inline_tf: [u8; SIFT_INLINE_MAX],
    pub flags: u8,
    pub max_bound: u8,
    pub slot: i32,
}

/// On-disk DICTIDX entry (formats 1..=9: 16B; Format 2.1 / FMT10+: 24B).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DictIdxEntry {
    pub prefix: u64,
    pub block_off: u64,
    pub slot_base: u32,
}

impl DictIdxEntry {
    pub const WIRE_SIZE_32: usize = 16;
    pub const WIRE_SIZE_64: usize = 24;

    pub fn to_bytes_32(self) -> [u8; 16] {
        let mut out = [0u8; 16];
        out[0..8].copy_from_slice(&self.prefix.to_le_bytes());
        out[8..12].copy_from_slice(&(self.block_off as u32).to_le_bytes());
        out[12..16].copy_from_slice(&self.slot_base.to_le_bytes());
        out
    }

    pub fn from_bytes_32(src: [u8; 16]) -> Self {
        Self {
            prefix: u64::from_le_bytes([
                src[0], src[1], src[2], src[3], src[4], src[5], src[6], src[7],
            ]),
            block_off: u64::from(u32::from_le_bytes([src[8], src[9], src[10], src[11]])),
            slot_base: u32::from_le_bytes([src[12], src[13], src[14], src[15]]),
        }
    }

    pub fn to_bytes_64(self) -> [u8; 24] {
        let mut out = [0u8; 24];
        out[0..8].copy_from_slice(&self.prefix.to_le_bytes());
        out[8..16].copy_from_slice(&self.block_off.to_le_bytes());
        out[16..20].copy_from_slice(&self.slot_base.to_le_bytes());
        out
    }

    pub fn from_bytes_64(src: [u8; 24]) -> Self {
        Self {
            prefix: u64::from_le_bytes([
                src[0], src[1], src[2], src[3], src[4], src[5], src[6], src[7],
            ]),
            block_off: u64::from_le_bytes([
                src[8], src[9], src[10], src[11], src[12], src[13], src[14], src[15],
            ]),
            slot_base: u32::from_le_bytes([src[16], src[17], src[18], src[19]]),
        }
    }
}

/// Summary written into `SiftSegHeaderData` when finishing a dictionary.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DictSections {
    pub nterms: u64,
    pub dict_off: u64,
    pub dict_len: u64,
    pub idx_off: u64,
    pub idx_len: u64,
    pub root_off: u64,
    pub root_n: u32,
    pub nslots: u32,
}
