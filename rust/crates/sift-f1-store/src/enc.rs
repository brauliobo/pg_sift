#![forbid(unsafe_code)]

//! Format 1 column format minors `3..55`, chunk/unit encoders (`COLU`/`COLK`),
//! and `DLTA` / `WBUFKEY` write-buffer wire codecs.
//!
//! Reuses `sift-codec` (`0xC5` cascade chunks, `0xC6` string lists) and
//! `sift-simd` (`popcount_slice`, `bits`) while preserving 100% bit-exact
//! Format 1 wire parity (`src/col/api/format.h`, `src/col/f1/{chunk.c,unit.c,enc/enc.h}`,
//! `src/table/f1/table.h`).

use sift_abi::align::align8;
use sift_abi::col::{
    SIFT_COLTAG_BOOLEAN, SIFT_COLTAG_JNULL, SIFT_COLTAG_MAX, SIFT_COLTAG_NUMBER,
    SIFT_COLTAG_OVF_MAX, SIFT_COLTAG_STRING, SIFT_COLTAG_UNKNOWN,
};
use sift_codec::{CcChunk, CcKind, CcPolicy, decode_strs, encode_chunk, encode_strs};
use sift_host::{Host, SiftError};
use sift_simd::popcount_slice;

use crate::wire::{MAX_HEAP_TUPLES_PER_PAGE, SIFT_SB_PAGES, WireCursor, corrupt_data};

// ============================================================================
// Column format minors `3..55` (`src/col/api/format.h`)
// ============================================================================

pub const SIFT_COL_FORMAT_MIN_READ: u8 = 3;
pub const SIFT_COL_FORMAT_TAGS: u8 = 4;
pub const SIFT_COL_FORMAT_VERS: u8 = 4;
pub const SIFT_COL_FORMAT_WIDE: u8 = 5;
pub const SIFT_COL_FORMAT_KINDS: u8 = 6;
pub const SIFT_COL_FORMAT_MINMAX: u8 = 7;
pub const SIFT_COL_FORMAT_CALENDAR: u8 = 8;
pub const SIFT_COL_FORMAT_ROWS: u8 = 9;
pub const SIFT_COL_FORMAT_SETS: u8 = 10;
pub const SIFT_COL_FORMAT_WIDE_ROWS: u8 = 11;
pub const SIFT_COL_FORMAT_SUPER: u8 = 12;
pub const SIFT_COL_FORMAT_RUNS: u8 = 13;
pub const SIFT_COL_FORMAT_DICTIDX: u8 = 14;
pub const SIFT_COL_FORMAT_PRESENCE: u8 = 15;
pub const SIFT_COL_FORMAT_MINOR_DEFAULT: u8 = 15;
pub const SIFT_COL_FORMAT_POINTTID: u8 = 16;
pub const SIFT_COL_FORMAT_KEYED: u8 = 17;
pub const SIFT_COL_FORMAT_HEADS: u8 = 18;
pub const SIFT_COL_FORMAT_EXCEPT: u8 = 19;
pub const SIFT_COL_FORMAT_HLL: u8 = 20;
pub const SIFT_COL_FORMAT_GORDER: u8 = 21;
pub const SIFT_COL_FORMAT_KTAB: u8 = 22;
pub const SIFT_COL_FORMAT_RUNL: u8 = 23;
pub const SIFT_COL_FORMAT_COUNT: u8 = 24;
pub const SIFT_COL_FORMAT_HASH: u8 = 25;
pub const SIFT_COL_FORMAT_CONTAIN: u8 = 26;
pub const SIFT_COL_FORMAT_TSIG: u8 = 29;
pub const SIFT_COL_FORMAT_FINEORD: u8 = 30;
pub const SIFT_COL_FORMAT_GROUPORD: u8 = 31;
pub const SIFT_COL_FORMAT_TEXTORD: u8 = 32;
pub const SIFT_COL_FORMAT_EXACTSLOT: u8 = 33;
pub const SIFT_COL_FORMAT_TABFIRST: u8 = 34;
pub const SIFT_COL_FORMAT_PACKED: u8 = 35;
pub const SIFT_COL_FORMAT_MEASLEN: u8 = 36;
pub const SIFT_COL_FORMAT_ROOT: u8 = 37;
pub const SIFT_COL_FORMAT_ADDRPACK: u8 = 38;
pub const SIFT_COL_FORMAT_DICTPACK: u8 = 39;
pub const SIFT_COL_FORMAT_ENDORD: u8 = 40;
pub const SIFT_COL_FORMAT_ORDLAYOUT: u8 = 41;
pub const SIFT_COL_FORMAT_TEXTPERM: u8 = 42;
pub const SIFT_COL_FORMAT_ROWKEY: u8 = 43;
pub const SIFT_COL_FORMAT_V43: u8 = 44;
pub const SIFT_COL_FORMAT_KEYJOURNAL: u8 = SIFT_COL_FORMAT_V43;
pub const SIFT_COL_FORMAT_CONN: u8 = SIFT_COL_FORMAT_V43;
pub const SIFT_COL_FORMAT_REFBUF: u8 = SIFT_COL_FORMAT_V43;
pub const SIFT_COL_FORMAT_SEEKORD: u8 = SIFT_COL_FORMAT_V43;
pub const SIFT_COL_FORMAT_SCOPE: u8 = 45;
pub const SIFT_COL_FORMAT_VSTORE: u8 = 46;
pub const SIFT_COL_FORMAT_TWOHOP: u8 = 49;
pub const SIFT_COL_FORMAT_SCOPEKEY: u8 = 50;
pub const SIFT_COL_FORMAT_KEYGROUPS: u8 = 51;
pub const SIFT_COL_FORMAT_M1: u8 = 52;
pub const SIFT_COL_FORMAT_TOMBDV: u8 = SIFT_COL_FORMAT_M1;
pub const SIFT_COL_FORMAT_WBUFKEY: u8 = 55;
pub const SIFT_COL_FORMAT_MAX_READ: u8 = SIFT_COL_FORMAT_WBUFKEY;

pub const SIFT_COL_MAX_COLS: usize = 128;
pub const SIFT_COL_DICT_MAX_ENTRY: usize = 255;
pub const SIFT_COL_DICT_MAX_BYTES: usize = 64 << 20;
pub const SIFT_COL_UNIT_MAX_ROWS: usize = SIFT_SB_PAGES * (MAX_HEAP_TUPLES_PER_PAGE as usize);

/// Validates whether a Format 1 column format minor is readable (`3..=55`).
#[inline]
pub const fn col_format_supported(minor: u8) -> bool {
    minor >= SIFT_COL_FORMAT_MIN_READ && minor <= SIFT_COL_FORMAT_MAX_READ
}

// ============================================================================
// Column chunk wire format (`SiftCChunk`, `SIFT_COLENC_*`, `SIFT_COLC_*`)
// ============================================================================

pub const SIFT_COLENC_CONST: u8 = 0;
pub const SIFT_COLENC_FOR: u8 = 1;
pub const SIFT_COLENC_PACK: u8 = 2;
pub const SIFT_COLENC_CC: u8 = 4;
pub const SIFT_COLENC_STRS: u8 = 5;
pub const SIFT_COLENC_ISTR: u8 = 6;

pub const SIFT_COLC_NULLS: u8 = 0x01;
pub const SIFT_COLC_OVF: u8 = 0x02;
pub const SIFT_COLC_TAGS: u8 = 0x04;
pub const SIFT_COLC_KINDS: u8 = 0x08;

const KINDS_ALLOWED: u64 = (1 << SIFT_COLTAG_STRING)
    | (1 << SIFT_COLTAG_NUMBER)
    | (1 << SIFT_COLTAG_BOOLEAN)
    | (1 << SIFT_COLTAG_JNULL);

/// Zone map flags (`SIFT_COLZ_*`).
pub const SIFT_COLZ_NOSUM: u32 = 0x01;
pub const SIFT_COLZ_NAN: u32 = 0x02;
pub const SIFT_COLZ_CONST: u32 = 0x04;
pub const SIFT_COLZ_OVERFLOW: u32 = 0x08;
pub const SIFT_COLZ_INLINE: u32 = 0x10;
pub const SIFT_COLZ_JNULL: u32 = 0x20;

/// Column storage kind (`SiftColStore`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum ColStore {
    #[default]
    Int = 0,
    Float = 1,
    Str = 2,
    Var = 3,
}

/// Per-unit column zone summary (`SiftCZone`).
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct SiftCZone {
    pub min: i64,
    pub max: i64,
    pub sum_i: i64,
    pub sum_f: f64,
    pub nnull: u32,
    pub nvals: u32,
    pub flags: u32,
    pub set: [u64; 4],
}

impl SiftCZone {
    /// Computes an exact zone summary over key-domain values.
    pub fn from_i64(
        keys: &[i64],
        nulls: Option<&[u64]>,
        ovf: Option<&[u64]>,
        store: ColStore,
    ) -> Self {
        let mut z = Self {
            min: i64::MAX,
            max: i64::MIN,
            nvals: keys.len() as u32,
            ..Self::default()
        };
        let mut has_val = false;
        let mut sum_acc: i128 = 0;
        let mut sum_f: f64 = 0.0;
        for (i, &k) in keys.iter().enumerate() {
            let is_null = nulls.is_some_and(|bm| ((bm[i / 64] >> (i % 64)) & 1) != 0);
            let is_ovf = ovf.is_some_and(|bm| ((bm[i / 64] >> (i % 64)) & 1) != 0);
            if is_ovf {
                z.flags |= SIFT_COLZ_OVERFLOW;
            }
            if is_null {
                z.nnull += 1;
                continue;
            }
            has_val = true;
            if k < z.min {
                z.min = k;
            }
            if k > z.max {
                z.max = k;
            }
            match store {
                ColStore::Int => sum_acc += i128::from(k),
                ColStore::Float => {
                    let f = sift_codec::f8_from_key(k);
                    if f.is_nan() {
                        z.flags |= SIFT_COLZ_NAN;
                    }
                    sum_f += f;
                }
                ColStore::Str => {
                    let b = (k as u64) & 255;
                    z.set[(b >> 6) as usize] |= 1u64 << (b & 63);
                }
                ColStore::Var => {}
            }
        }
        if !has_val {
            z.min = 0;
            z.max = 0;
        } else if z.min == z.max {
            z.flags |= SIFT_COLZ_CONST;
        }
        if store == ColStore::Int {
            if sum_acc < i128::from(i64::MIN) || sum_acc > i128::from(i64::MAX) {
                z.flags |= SIFT_COLZ_NOSUM;
            } else {
                z.sum_i = sum_acc as i64;
            }
        } else if store == ColStore::Float {
            z.sum_f = sum_f;
        }
        z
    }
}

#[inline]
pub const fn words_of(n: usize) -> usize {
    n.div_ceil(64)
}

#[inline]
pub const fn tags_bytes(novf: usize) -> usize {
    align8(novf.div_ceil(2))
}

#[inline]
const fn chunk_codec_valid(enc: u8, bits: u8) -> bool {
    match enc {
        SIFT_COLENC_CONST | SIFT_COLENC_CC | SIFT_COLENC_STRS | SIFT_COLENC_ISTR => bits == 0,
        SIFT_COLENC_FOR => matches!(bits, 8 | 16 | 32 | 64),
        SIFT_COLENC_PACK => bits >= 1 && bits <= 31 && bits != 8 && bits != 16,
        _ => false,
    }
}

#[inline]
const fn chunk_codec_paylen(enc: u8, bits: u8, n: usize) -> usize {
    match enc {
        SIFT_COLENC_FOR => n * (bits as usize / 8),
        SIFT_COLENC_PACK => words_of(n) * 8 * (bits as usize),
        _ => 0,
    }
}

/// Decoded Format 1 column chunk (`SiftCChunk`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct F1Chunk {
    pub enc: u8,
    pub bits: u8,
    pub flags: u8,
    pub n: u32,
    pub base: i64,
    pub nulls: Option<Vec<u64>>,
    pub ovf: Option<Vec<u64>>,
    pub tags: Option<Vec<u8>>,
    pub kmask: u8,
    pub kinds: [Option<Vec<u64>>; 8],
    pub payload: Vec<u8>,
}

/// Optional metadata carried alongside a chunk's values (`nulls`, `ovf`, nibble `tags`, `kinds`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ChunkMeta<'a> {
    pub nulls: Option<&'a [u64]>,
    pub ovf: Option<&'a [u64]>,
    /// One tag (`0..=SIFT_COLTAG_OVF_MAX`) per set bit in `ovf`.
    pub ovf_tags: Option<&'a [u8]>,
    /// Non-overflow slot kind bitmaps indexed by `SIFT_COLTAG_*` (`1..=SIFT_COLTAG_MAX`).
    pub kinds: [Option<&'a [u64]>; 8],
}

fn write_chunk_header_and_meta(
    out: &mut Vec<u8>,
    enc: u8,
    bits: u8,
    n: u32,
    base: i64,
    meta: &ChunkMeta<'_>,
) -> Result<(), SiftError> {
    let words = words_of(n as usize);
    let mut flags = 0u8;
    if meta.nulls.is_some() {
        flags |= SIFT_COLC_NULLS;
    }
    if meta.ovf.is_some() {
        if meta.nulls.is_none() {
            return Err(SiftError::InvalidParam {
                msg: "SIFT_COLC_OVF requires SIFT_COLC_NULLS".to_owned(),
            });
        }
        flags |= SIFT_COLC_OVF;
    }
    if meta.ovf_tags.is_some() {
        if meta.ovf.is_none() {
            return Err(SiftError::InvalidParam {
                msg: "SIFT_COLC_TAGS requires SIFT_COLC_OVF".to_owned(),
            });
        }
        flags |= SIFT_COLC_TAGS;
    }
    let mut kmask = 0u8;
    for tag in 1..=SIFT_COLTAG_MAX {
        if meta.kinds[tag as usize].is_some() {
            kmask |= 1u8 << tag;
        }
    }
    if kmask != 0 {
        flags |= SIFT_COLC_KINDS;
    }
    out.push(enc);
    out.push(bits);
    out.push(flags);
    out.push(0);
    out.extend_from_slice(&n.to_le_bytes());
    out.extend_from_slice(&base.to_le_bytes());

    if let Some(nulls) = meta.nulls {
        for &w in &nulls[..words] {
            out.extend_from_slice(&w.to_le_bytes());
        }
    }
    if let Some(ovf) = meta.ovf {
        for &w in &ovf[..words] {
            out.extend_from_slice(&w.to_le_bytes());
        }
    }
    if let Some(tags) = meta.ovf_tags {
        let tb = tags_bytes(tags.len());
        let start = out.len();
        out.resize(start + tb, 0);
        for (k, &t) in tags.iter().enumerate() {
            out[start + k / 2] |= (t & 0x0F) << ((k % 2) * 4);
        }
    }
    if kmask != 0 {
        out.extend_from_slice(&u64::from(kmask).to_le_bytes());
        for tag in 1..=SIFT_COLTAG_MAX {
            if let Some(bm) = meta.kinds[tag as usize] {
                for &w in &bm[..words] {
                    out.extend_from_slice(&w.to_le_bytes());
                }
            }
        }
    }
    Ok(())
}

/// Encodes an integer/float key-domain column chunk (`CONST`, `FOR`, `PACK`, or `CC` via `sift-codec`).
pub fn encode_i64_chunk<H: Host>(
    host: &H,
    vals: &[i64],
    meta: &ChunkMeta<'_>,
    policy: Option<&CcPolicy>,
) -> Result<Vec<u8>, SiftError> {
    let n = vals.len() as u32;
    let mut out = Vec::new();
    if vals.is_empty() {
        write_chunk_header_and_meta(&mut out, SIFT_COLENC_CONST, 0, 0, 0, meta)?;
        return Ok(out);
    }

    // Compute min/max over non-NULL entries.
    let mut min_v = i64::MAX;
    let mut max_v = i64::MIN;
    let mut any = false;
    for (i, &v) in vals.iter().enumerate() {
        if meta
            .nulls
            .is_some_and(|bm| ((bm[i / 64] >> (i % 64)) & 1) != 0)
        {
            continue;
        }
        any = true;
        min_v = min_v.min(v);
        max_v = max_v.max(v);
    }
    if !any || min_v == max_v {
        let base = if any { min_v } else { 0 };
        write_chunk_header_and_meta(&mut out, SIFT_COLENC_CONST, 0, n, base, meta)?;
        return Ok(out);
    }

    // Use `sift-codec` `0xC5` cascade when a compression policy is supplied.
    if let Some(pol) = policy {
        let mut cc_blob = Vec::new();
        let _info = encode_chunk(&mut cc_blob, CcKind::Int, vals, meta.nulls, pol, host)?;
        write_chunk_header_and_meta(&mut out, SIFT_COLENC_CC, 0, n, 0, meta)?;
        out.extend_from_slice(&cc_blob);
        let pad = align8(out.len()) - out.len();
        out.resize(out.len() + pad, 0);
        return Ok(out);
    }

    // Plain FOR / PACK selection.
    let span = (max_v as u64).wrapping_sub(min_v as u64);
    let bit_width = if span == 0 {
        0u8
    } else {
        (64 - span.leading_zeros()) as u8
    };
    let (enc, bits) = if bit_width <= 8 {
        if (1..8).contains(&bit_width) {
            (SIFT_COLENC_PACK, bit_width)
        } else {
            (SIFT_COLENC_FOR, 8)
        }
    } else if bit_width <= 16 {
        if bit_width < 16 {
            (SIFT_COLENC_PACK, bit_width)
        } else {
            (SIFT_COLENC_FOR, 16)
        }
    } else if bit_width <= 31 {
        (SIFT_COLENC_PACK, bit_width)
    } else if bit_width == 32 {
        (SIFT_COLENC_FOR, 32)
    } else {
        (SIFT_COLENC_FOR, 64)
    };

    write_chunk_header_and_meta(&mut out, enc, bits, n, min_v, meta)?;
    match enc {
        SIFT_COLENC_FOR => {
            for (i, &v) in vals.iter().enumerate() {
                let is_null = meta
                    .nulls
                    .is_some_and(|bm| ((bm[i / 64] >> (i % 64)) & 1) != 0);
                let delta = if is_null {
                    0u64
                } else {
                    (v as u64).wrapping_sub(min_v as u64)
                };
                match bits {
                    8 => out.push(delta as u8),
                    16 => out.extend_from_slice(&(delta as u16).to_le_bytes()),
                    32 => out.extend_from_slice(&(delta as u32).to_le_bytes()),
                    64 => out.extend_from_slice(&delta.to_le_bytes()),
                    _ => unreachable!(),
                }
            }
        }
        SIFT_COLENC_PACK => {
            let total_bytes = chunk_codec_paylen(SIFT_COLENC_PACK, bits, vals.len());
            let start = out.len();
            out.resize(start + total_bytes, 0);
            let dst = &mut out[start..];
            for (i, &v) in vals.iter().enumerate() {
                let is_null = meta
                    .nulls
                    .is_some_and(|bm| ((bm[i / 64] >> (i % 64)) & 1) != 0);
                let delta = if is_null {
                    0u64
                } else {
                    (v as u64).wrapping_sub(min_v as u64)
                };
                let bitpos = i * (bits as usize);
                put_bits_le(dst, bitpos, delta, bits as usize);
            }
        }
        _ => unreachable!(),
    }
    let pad = align8(out.len()) - out.len();
    out.resize(out.len() + pad, 0);
    Ok(out)
}

/// Computes the 8-byte order-preserving string prefix key (`sift_col_str_prefix`).
pub fn str_prefix_key(s: &[u8]) -> i64 {
    let mut b = [0u8; 8];
    let take = s.len().min(8);
    b[..take].copy_from_slice(&s[..take]);
    (u64::from_be_bytes(b) ^ (1u64 << 63)) as i64
}

/// Encodes a `STRS` (VAR) or `ISTR` (inline STR) chunk delegating to `sift-codec::encode_strs`.
pub fn encode_str_chunk<H: Host>(
    host: &H,
    strs: &[&[u8]],
    meta: &ChunkMeta<'_>,
    policy: &CcPolicy,
    inline_str: bool,
) -> Result<Vec<u8>, SiftError> {
    let n = strs.len() as u32;
    let enc = if inline_str {
        SIFT_COLENC_ISTR
    } else {
        SIFT_COLENC_STRS
    };
    let mut out = Vec::new();
    write_chunk_header_and_meta(&mut out, enc, 0, n, 0, meta)?;

    let mut offsets = Vec::with_capacity(strs.len() + 1);
    let mut flat = Vec::new();
    offsets.push(0u32);
    for (i, s) in strs.iter().enumerate() {
        let is_null = meta
            .nulls
            .is_some_and(|bm| ((bm[i / 64] >> (i % 64)) & 1) != 0);
        if !is_null {
            flat.extend_from_slice(s);
        }
        offsets.push(flat.len() as u32);
    }
    let mut strs_blob = Vec::new();
    encode_strs(&mut strs_blob, &offsets, &flat, policy, None, host)?;

    if inline_str {
        let prefixes: Vec<i64> = strs
            .iter()
            .enumerate()
            .map(|(i, s)| {
                if meta
                    .nulls
                    .is_some_and(|bm| ((bm[i / 64] >> (i % 64)) & 1) != 0)
                {
                    0
                } else {
                    str_prefix_key(s)
                }
            })
            .collect();
        let mut pre_blob = Vec::new();
        let _info = encode_chunk(
            &mut pre_blob,
            CcKind::Int,
            &prefixes,
            meta.nulls,
            policy,
            host,
        )?;
        let pad = align8(pre_blob.len()) - pre_blob.len();
        pre_blob.resize(pre_blob.len() + pad, 0);
        out.extend_from_slice(&(pre_blob.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&pre_blob);
    }
    out.extend_from_slice(&strs_blob);
    let pad = align8(out.len()) - out.len();
    out.resize(out.len() + pad, 0);
    Ok(out)
}

/// Parses and strictly validates a Format 1 column chunk (`sift_cchunk_parse`).
pub fn parse_f1_chunk(bytes: &[u8]) -> Result<F1Chunk, SiftError> {
    if bytes.len() < 16 {
        return Err(corrupt_data("F1 chunk header truncated"));
    }
    let mut c = WireCursor::new(bytes);
    let enc = c.read_u8()?;
    let bits = c.read_u8()?;
    let flags = c.read_u8()?;
    let _pad = c.read_u8()?;
    let n = c.read_u32()?;
    let base = c.read_i64()?;

    let valid_flags = SIFT_COLC_NULLS | SIFT_COLC_OVF | SIFT_COLC_TAGS | SIFT_COLC_KINDS;
    if (flags & !valid_flags) != 0
        || ((flags & SIFT_COLC_OVF) != 0 && (flags & SIFT_COLC_NULLS) == 0)
        || ((flags & SIFT_COLC_TAGS) != 0 && (flags & SIFT_COLC_OVF) == 0)
        || !chunk_codec_valid(enc, bits)
        || n > (1u32 << 28)
    {
        return Err(corrupt_data(format!(
            "invalid F1 chunk header (enc={enc}, bits={bits}, flags=0x{flags:02x}, n={n})"
        )));
    }
    let words = words_of(n as usize);
    let tail_mask = if n % 64 != 0 { !0u64 << (n % 64) } else { 0 };

    let nulls = if (flags & SIFT_COLC_NULLS) != 0 {
        let mut bm = Vec::with_capacity(words);
        for _ in 0..words {
            bm.push(c.read_u64()?);
        }
        if tail_mask != 0 && (bm[words - 1] & tail_mask) != 0 {
            return Err(corrupt_data("F1 chunk nulls bitmap has trailing bits set"));
        }
        Some(bm)
    } else {
        None
    };

    let ovf = if (flags & SIFT_COLC_OVF) != 0 {
        let mut bm = Vec::with_capacity(words);
        for _ in 0..words {
            bm.push(c.read_u64()?);
        }
        if tail_mask != 0 && (bm[words - 1] & tail_mask) != 0 {
            return Err(corrupt_data("F1 chunk ovf bitmap has trailing bits set"));
        }
        if let Some(nul) = &nulls {
            for (o, nl) in bm.iter().zip(nul.iter()) {
                if (o & !nl) != 0 {
                    return Err(corrupt_data("F1 chunk ovf bit set without null bit"));
                }
            }
        }
        Some(bm)
    } else {
        None
    };

    let tags = if (flags & SIFT_COLC_TAGS) != 0 {
        let novf = ovf.as_ref().map_or(0, |bm| popcount_slice(bm) as usize);
        let tb = tags_bytes(novf);
        let raw = c.read_bytes(tb)?;
        for k in 0..novf {
            let nib = (raw[k / 2] >> ((k % 2) * 4)) & 0x0F;
            if nib > SIFT_COLTAG_OVF_MAX {
                return Err(corrupt_data("F1 chunk ovf tag out of range"));
            }
        }
        for k in novf..tb * 2 {
            let nib = (raw[k / 2] >> ((k % 2) * 4)) & 0x0F;
            if nib != 0 {
                return Err(corrupt_data("F1 chunk trailing tag nibble non-zero"));
            }
        }
        Some(raw.to_vec())
    } else {
        None
    };

    let mut kmask = 0u8;
    let mut kinds: [Option<Vec<u64>>; 8] = Default::default();
    if (flags & SIFT_COLC_KINDS) != 0 {
        let head = c.read_u64()?;
        kmask = head as u8;
        if head != u64::from(kmask) || head == 0 || (head & !KINDS_ALLOWED) != 0 {
            return Err(corrupt_data(format!("invalid F1 chunk kmask 0x{head:x}")));
        }
        for tag in 1..=SIFT_COLTAG_MAX {
            if ((kmask >> tag) & 1) != 0 {
                let mut bm = Vec::with_capacity(words);
                let mut any = 0u64;
                for w in 0..words {
                    let m = c.read_u64()?;
                    let nul = nulls.as_ref().map_or(0, |v| v[w]);
                    let ov = ovf.as_ref().map_or(0, |v| v[w]);
                    if (w + 1 == words && tail_mask != 0 && (m & tail_mask) != 0)
                        || (m & ov) != 0
                        || if tag == SIFT_COLTAG_JNULL {
                            (m & !nul) != 0
                        } else {
                            (m & nul) != 0
                        }
                    {
                        return Err(corrupt_data(
                            "F1 chunk kind bitmap violates null/ovf invariant",
                        ));
                    }
                    for prev_tag in 1..tag {
                        if let Some(prev) = &kinds[prev_tag as usize]
                            && (m & prev[w]) != 0
                        {
                            return Err(corrupt_data("F1 chunk slot has two kind bits"));
                        }
                    }
                    any |= m;
                    bm.push(m);
                }
                if any == 0 {
                    return Err(corrupt_data("F1 chunk kind bitmap is empty"));
                }
                kinds[tag as usize] = Some(bm);
            }
        }
    }

    let whole = matches!(enc, SIFT_COLENC_CC | SIFT_COLENC_STRS | SIFT_COLENC_ISTR);
    let paylen = if whole {
        c.remaining()
    } else {
        chunk_codec_paylen(enc, bits, n as usize)
    };
    if c.remaining() < paylen || (whole && (paylen == 0 || paylen % 8 != 0 || n == 0)) {
        return Err(corrupt_data("F1 chunk payload length invalid or truncated"));
    }
    let payload = c.read_bytes(paylen)?.to_vec();
    if enc == SIFT_COLENC_ISTR {
        let _ = split_istr_payload(&payload)?;
    }

    Ok(F1Chunk {
        enc,
        bits,
        flags,
        n,
        base,
        nulls,
        ovf,
        tags,
        kmask,
        kinds,
        payload,
    })
}

fn split_istr_payload(payload: &[u8]) -> Result<(&[u8], &[u8]), SiftError> {
    if payload.len() < 8 {
        return Err(corrupt_data("ISTR payload shorter than 8 bytes"));
    }
    let plen = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]) as usize;
    let zero = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
    if zero != 0 || plen == 0 || !plen.is_multiple_of(8) || 8 + plen + 8 > payload.len() {
        return Err(corrupt_data("ISTR prefix length malformed"));
    }
    Ok((&payload[8..8 + plen], &payload[8 + plen..]))
}

impl F1Chunk {
    /// Decodes numeric/dictionary-code values to `Vec<i64>` (NULL slots become 0).
    pub fn decode_i64<H: Host>(&self, host: &H) -> Result<Vec<i64>, SiftError> {
        let n = self.n as usize;
        let mut out = vec![0i64; n];
        match self.enc {
            SIFT_COLENC_CONST => {
                out.fill(self.base);
            }
            SIFT_COLENC_FOR => {
                let mut c = WireCursor::new(&self.payload);
                for slot in &mut out {
                    let d = match self.bits {
                        8 => u64::from(c.read_u8()?),
                        16 => u64::from(c.read_u16()?),
                        32 => u64::from(c.read_u32()?),
                        64 => c.read_u64()?,
                        _ => return Err(corrupt_data("invalid FOR bit width")),
                    };
                    *slot = (self.base as u64).wrapping_add(d) as i64;
                }
            }
            SIFT_COLENC_PACK => {
                for (i, slot) in out.iter_mut().enumerate() {
                    let d =
                        get_bits_le(&self.payload, i * (self.bits as usize), self.bits as usize);
                    *slot = (self.base as u64).wrapping_add(d) as i64;
                }
            }
            SIFT_COLENC_CC => {
                let cc = CcChunk::open_rows(&self.payload, false, self.n, host)?;
                cc.decode(&mut out)?;
            }
            _ => {
                return Err(corrupt_data(format!(
                    "chunk enc {} cannot decode as i64",
                    self.enc
                )));
            }
        }
        if let Some(nulls) = &self.nulls {
            for (i, slot) in out.iter_mut().enumerate() {
                if ((nulls[i / 64] >> (i % 64)) & 1) != 0 {
                    *slot = 0;
                }
            }
        }
        Ok(out)
    }

    /// Decodes `STRS` or `ISTR` chunk into `(offsets, bytes)`.
    pub fn decode_strs<H: Host>(&self, host: &H) -> Result<(Vec<u32>, Vec<u8>), SiftError> {
        let blob = match self.enc {
            SIFT_COLENC_STRS => &self.payload[..],
            SIFT_COLENC_ISTR => split_istr_payload(&self.payload)?.1,
            _ => {
                return Err(corrupt_data(format!(
                    "chunk enc {} holds no strings",
                    self.enc
                )));
            }
        };
        decode_strs(blob, self.n, host)
    }

    /// Returns the overflow/kind tag of slot `idx` (`0` if none).
    pub fn slot_tag(&self, idx: u32) -> u8 {
        let i = idx as usize;
        if let (Some(ovf), Some(tags)) = (&self.ovf, &self.tags)
            && ((ovf[i / 64] >> (i % 64)) & 1) != 0
        {
            let mut k = popcount_slice(&ovf[..i / 64]) as usize;
            let mask = (1u64 << (i % 64)) - 1;
            k += (ovf[i / 64] & mask).count_ones() as usize;
            return (tags[k / 2] >> ((k % 2) * 4)) & 0x0F;
        }
        for tag in 1..=SIFT_COLTAG_MAX {
            if let Some(bm) = &self.kinds[tag as usize]
                && ((bm[i / 64] >> (i % 64)) & 1) != 0
            {
                return tag;
            }
        }
        SIFT_COLTAG_UNKNOWN
    }
}

pub(crate) fn put_bits_le(dst: &mut [u8], bitpos: usize, val: u64, bits: usize) {
    for k in 0..bits {
        if ((val >> k) & 1) != 0 {
            let bp = bitpos + k;
            dst[bp >> 3] |= 1u8 << (bp & 7);
        }
    }
}

pub(crate) fn get_bits_le(src: &[u8], bitpos: usize, bits: usize) -> u64 {
    let mut acc = 0u64;
    for k in 0..bits {
        let bp = bitpos + k;
        if ((src[bp >> 3] >> (bp & 7)) & 1) != 0 {
            acc |= 1u64 << k;
        }
    }
    acc
}

pub use crate::unit::*;
