//! Pure-Rust C-ABI FSST symbol table layout, indexing, and longest-code lookup
//! (`#![forbid(unsafe_code)]`).

use crate::fsst::{FSST_BUCKETS, FSST_ESCAPE, FSST_MAX_SYMBOLS, FSST_SYMBOL_BYTES, FsstTable};

const BUCKET_BITS: u32 = 9;

/// C-ABI mirror of `SiftFsstBucket` in `src/col/fsst.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftFsstBucket {
    pub prefix: u16,
    pub at: u8,
    pub n: u8,
}

/// C-ABI mirror of `SiftFsst` in `src/col/fsst.h`.
#[repr(C)]
#[derive(Clone, Debug)]
pub struct SiftFsst {
    pub nsym: u32,
    pub len: [u8; 256],
    pub sym: [[u8; FSST_SYMBOL_BYTES]; 256],
    pub mask: [u64; 256],
    pub single: [u8; 256],
    pub maxlen: [u8; 256],
    pub bucket: [SiftFsstBucket; FSST_BUCKETS],
    pub order: [u8; FSST_MAX_SYMBOLS],
}

impl Default for SiftFsst {
    fn default() -> Self {
        Self {
            nsym: 0,
            len: [0; 256],
            sym: [[0; FSST_SYMBOL_BYTES]; 256],
            mask: [0; 256],
            single: [0; 256],
            maxlen: [0; 256],
            bucket: [SiftFsstBucket::default(); FSST_BUCKETS],
            order: [0; FSST_MAX_SYMBOLS],
        }
    }
}

#[inline]
pub fn bucket_hash(prefix: u32) -> usize {
    (prefix.wrapping_mul(0x9E37_79B1) >> (32 - BUCKET_BITS)) as usize
}

#[inline]
pub fn sym_prefix(t: &SiftFsst, code: usize) -> u32 {
    u32::from(t.sym[code][0]) | (u32::from(t.sym[code][1]) << 8)
}

pub fn set_symbol(t: &mut SiftFsst, code: usize, bytes: &[u8]) {
    t.sym[code] = [0u8; FSST_SYMBOL_BYTES];
    let l = bytes.len();
    t.sym[code][..l].copy_from_slice(bytes);
    t.len[code] = l as u8;
    t.mask[code] = if l == 8 { u64::MAX } else { (1u64 << (8 * l)) - 1 };
}

pub fn bucket_idx_of(t: &mut SiftFsst, prefix: u32) -> usize {
    let mut h = bucket_hash(prefix);
    while t.bucket[h].n != 0 && u32::from(t.bucket[h].prefix) != prefix {
        h = (h + 1) & (FSST_BUCKETS - 1);
    }
    t.bucket[h].prefix = prefix as u16;
    h
}

pub fn index_table(t: &mut SiftFsst) {
    let mut fill = [0u8; FSST_BUCKETS];
    set_symbol(t, usize::from(FSST_ESCAPE), &[]);
    t.len[usize::from(FSST_ESCAPE)] = 1;
    t.single.fill(FSST_ESCAPE);
    t.maxlen.fill(1);
    t.bucket.fill(SiftFsstBucket::default());
    t.order.fill(0);
    let nsym = (t.nsym as usize).min(FSST_MAX_SYMBOLS);
    for c in 0..nsym {
        let b = usize::from(t.sym[c][0]);
        t.maxlen[b] = t.maxlen[b].max(t.len[c]);
        if t.len[c] > 1 {
            let prefix = sym_prefix(t, c);
            let bi = bucket_idx_of(t, prefix);
            t.bucket[bi].n += 1;
        } else if t.single[b] == FSST_ESCAPE {
            t.single[b] = c as u8;
        }
    }
    let mut at = 0u32;
    for bk in &mut t.bucket {
        bk.at = at as u8;
        at += u32::from(bk.n);
    }
    for c in 0..nsym {
        if t.len[c] == 1 {
            continue;
        }
        let prefix = sym_prefix(t, c);
        let bi = bucket_idx_of(t, prefix);
        let bk_at = usize::from(t.bucket[bi].at);
        let mut i = bk_at + usize::from(fill[bi]);
        fill[bi] += 1;
        while i > bk_at && t.len[usize::from(t.order[i - 1])] < t.len[c] {
            t.order[i] = t.order[i - 1];
            i -= 1;
        }
        t.order[i] = c as u8;
    }
}

pub fn write_rust_table_to_c(src: &FsstTable, dst: &mut SiftFsst) {
    *dst = src.0.clone();
}

/// Encodes `tbl` into the 8-byte-padded wire format at the start of `dst`, returning bytes written or 0 if too small.
pub fn encode_c_table(tbl: &SiftFsst, dst: &mut [u8]) -> usize {
    let nsym = (tbl.nsym as usize).min(FSST_MAX_SYMBOLS);
    let Some(lens) = tbl.len.get(..nsym) else {
        return 0;
    };
    let raw_len = 4 + nsym + lens.iter().map(|&l| usize::from(l)).sum::<usize>();
    let padded = (raw_len + 7) & !7;
    if dst.len() < padded {
        return 0;
    }
    let buf = &mut dst[..padded];
    buf[0..4].copy_from_slice(&(nsym as u32).to_le_bytes());
    buf[4..4 + nsym].copy_from_slice(lens);
    let mut at = 4 + nsym;
    for (c, &l_u8) in lens.iter().enumerate() {
        let l = usize::from(l_u8);
        let Some(src) = tbl.sym.get(c).and_then(|s| s.get(..l)) else {
            return 0;
        };
        let Some(dst) = buf.get_mut(at..at + l) else {
            return 0;
        };
        dst.copy_from_slice(src);
        at += l;
    }
    buf[at..padded].fill(0);
    padded
}

#[inline]
pub fn load_le_bytes(s: &[u8]) -> u64 {
    if s.len() >= 8 {
        u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]])
    } else {
        let mut buf = [0u8; 8];
        buf[..s.len()].copy_from_slice(s);
        u64::from_le_bytes(buf)
    }
}

#[inline]
pub fn longest_code(t: &SiftFsst, w: u64, n: usize) -> u8 {
    if n < 2 {
        return t.single[(w & 0xFF) as usize];
    }
    let prefix = (w & 0xFFFF) as u32;
    let mut h = bucket_hash(prefix);
    while t.bucket[h].n != 0 {
        let bk = t.bucket[h];
        if u32::from(bk.prefix) == prefix {
            let start = usize::from(bk.at);
            let end = start + usize::from(bk.n);
            for &code in &t.order[start..end] {
                let ci = usize::from(code);
                if usize::from(t.len[ci]) <= n {
                    let sym_w = u64::from_le_bytes(t.sym[ci]);
                    if ((w ^ sym_w) & t.mask[ci]) == 0 {
                        return code;
                    }
                }
            }
            break;
        }
        h = (h + 1) & (FSST_BUCKETS - 1);
    }
    t.single[(w & 0xFF) as usize]
}
