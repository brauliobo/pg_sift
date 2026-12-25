#![forbid(unsafe_code)]

//! Columnar granules (`GRN2`), 256-row framed chunks (`SIFT_ENC_FRAMED`),
//! partial-frame lazy I/O, compressed filter pushdown (`cfilt`), and `SKP2`
//! skip indexes with 100% wire-format parity against C `src/col/granule/` and
//! `src/col/skip/`.

pub mod cfilt;
pub mod dec;
pub mod dec_read;
pub mod enc;
pub mod enc_str;
pub mod filter;
pub mod filter_cache;
pub mod filter_eval;
pub mod framed;
pub mod granule_algo;
pub mod part;
pub mod skip;
pub mod skip_build;
pub mod skip_zone;
pub mod tid;
pub mod types;
pub mod vec;

use sift_abi::SiftStatus;
use sift_codec::{CcAlg, CcMode, CcPolicy, CcTag, cc_tag_bit, f8_from_key, f8_key};
use sift_host::{Host, SiftError};
use sift_simd::agg::crc32c;

pub use cfilt::{
    CFILT_DENSE_WORDS, CFILT_WORDS, CfBounds, CfKind, CfResult, CfStats, CfTest, CfiltMask,
    cf_bool, cf_dict_match_sorted, cf_rle, filter_cc_live, set_i64_keys,
};
pub use dec::{ExcReader, GranuleDict, GranuleView, OpenedChunk, StrCell};
pub use enc::{assemble_granule, encode_chunk, encode_granule};
pub use enc_str::{DictEnc, part_dict_max};
pub use filter::{
    CfiltPred, CfiltResult, ColDef, ColOp, ColPred, ColStore, DictPredCache, FsstPredCache,
    PredVal, compile_cfilt, granule_filter_compressed, granule_filter_compressed_live,
    granule_filter_ex,
};
pub use framed::{FrameRef, frames_int_filter, frames_put};
pub use part::{ByteSource, CountingSource, LazyGranule, RangeZone, SliceSource};
pub use skip::{
    AuxBudget, MinMaxZone, SKIP_BLOOM_MAX_PROBES, SKIP_DECL_BLOOM, SKIP_DECL_TRIGRAM,
    SKIP_DESC_EXPLICIT, SKIP_DICT_MAX, SKIP_EXACT_HASHES, SKIP_EXACT_MAX, SKIP_FILTER_MIN_ROWS,
    SKIP_GRAN_EMPTY, SKIP_GRAN_NONE, SKIP_GRAN_PRESENT, SKIP_MAGIC, SKIP_NKINDS,
    SKIP_SATURATED_PCT, SKIP_SPAN, SKIP_TRIGRAM_MAX_BLOCKS, SKIP_TRIGRAM_SATURATE, SKIP_VERSION,
    SkipColDesc, SkipIndexHeader, SkipIndexReader, SkipIntBitset64, SkipKind, SkipQuery,
    SkipVerdict, skip_decl_take, skip_hash_bytes, skip_hash_i64, skip_hash_trigram,
    skip_param_joins, skip_trigram, verify_skip_index,
};
pub use skip_build::{build_skip_index, join_skip_indexes};
pub use tid::{
    TID_MODE_BLK_BITMAP, TID_MODE_BLK_DICT, TID_MODE_LINEAR, TID_MODE_PFOR_MINI,
    TID_MODE_SEQ_DELTA, TID_OFFS_GUESSED, TID_PFOR_ZSTD, TidBlockHeader,
};
pub use types::{
    ChunkFrameHdr, ChunkOpts, ChunkRef, ColHint, ColIn, ColKind, CompressTier, DictKind, ExcEntry,
    ExcHeader, GranuleDesc, GranuleHeader, GranuleIn, KeyPresentHdr, KeyPresentMode, PartDict,
    PartDicts, key_row_present,
};
pub use vec::{
    MaskState, SIFT_VEC_LEN, SIFT_VEC_WORDS, StrView, VecCursor, VecData, VecType, decode_vec,
};

/* ===================== Wire Format Constants ===================== */

/// Magic word of a `GRN2` granule record (`0x47524E32`, `"GRN2"`).
pub const GRANULE_MAGIC: u32 = 0x4752_4E32;
pub const GRANULE_ROWS: usize = 8192;
pub const COL_TID_IDX: usize = 0;
pub const GRANULE_HDR_PREFIX: usize = 16;
pub const CHUNK_REF_SIZE: usize = 16;
pub const GRANULE_DESC_SIZE: usize = 64;
pub const CHUNK_FRAME_HDR_SIZE: usize = 8;
pub const EXC_HDR_SIZE: usize = 8;
pub const EXC_ENTRY_SIZE: usize = 8;
pub const KEY_PRESENT_HDR_SIZE: usize = 8;

pub const FRAME_ROWS: usize = 256;
pub const NULL_SPARSE_MAX_DIV: usize = 16;
pub const POINT_ROWS_MAX: usize = 2048;
pub const FRAMED_LARGE_MIN_BYTES: usize = 16_384;
pub const FRAMED_LARGE_MAX_PCT: u64 = 115;

pub const GDESC_ALL_FROZEN: u16 = 1 << 0;
pub const GDESC_HAS_PREAGG: u16 = 1 << 1;
pub const GDESC_HAS_NULLS: u16 = 1 << 2;
pub const GDESC_SINGLE_XACT: u16 = 1 << 4;
pub const GDESC_PREAGG_SKIP: u16 = 1 << 5;

pub const ENC_MASK: u16 = 0x00FF;
pub const ENC_NULL_SPARSE: u16 = 0x0100;
pub const ENC_PART_DICT: u16 = 0x0200;
pub const ENC_NONNULL_SPARSE: u16 = 0x0400;
pub const ENC_KEY_ALL_PRESENT: u16 = 0x0800;
pub const ENC_KEY_ALL_ABSENT: u16 = 0x1000;
pub const ENC_KEY_EQ_VALID: u16 = 0x2000;
pub const ENC_KEY_HAS_MASK: u16 = 0x4000;
pub const ENC_KEY_ANY: u16 =
    ENC_KEY_ALL_PRESENT | ENC_KEY_ALL_ABSENT | ENC_KEY_EQ_VALID | ENC_KEY_HAS_MASK;
pub const ENC_FRAMED: u16 = 0x8000;

pub const CHUNK_ALL_VALID: u16 = 1 << 0;
pub const CHUNK_ALL_NULL: u16 = 1 << 1;
pub const CHUNK_HAS_KINDS: u16 = 1 << 2;
pub const CHUNK_COMPRESSED: u16 = 1 << 3;
pub const CHUNK_HAS_OVERFLOW: u16 = 1 << 4;
pub const CHUNK_ELEMS: u16 = 1 << 5;
pub const CHUNK_GROUP_SHIFT: u16 = 6;
pub const CHUNK_GROUP_MAX: u16 = 1023;

pub const EXC_MASK_WORDS: usize = GRANULE_ROWS / 64;
pub const EXC_SPARSE_MAX: u16 = 511;
pub const EXC_MASK_MIN_ROWS: usize = 2048;
pub const EXC_MASKED: u16 = 1 << 0;
pub const EXC_KINDS_PACKED: u16 = 1 << 1;

pub const COLTAG_UNKNOWN: u8 = sift_abi::col::SIFT_COLTAG_UNKNOWN;
pub const COLTAG_NONE: u8 = sift_abi::col::SIFT_COLTAG_NONE;
pub const COLTAG_JNULL: u8 = sift_abi::col::SIFT_COLTAG_JNULL;
pub const COLTAG_OBJECT: u8 = sift_abi::col::SIFT_COLTAG_OBJECT;
pub const COLTAG_ARRAY: u8 = sift_abi::col::SIFT_COLTAG_ARRAY;
pub const COLTAG_WIDE_BLOB: u8 = sift_abi::col::SIFT_COLTAG_WIDE_BLOB;

pub const CENC_TID_DELTA: u16 = 1;
pub const CENC_INT_FOR: u16 = 2;
pub const CENC_INT_DELTA: u16 = 3;
pub const CENC_INT_CONST: u16 = 4;
pub const CENC_DICT_CODE: u16 = 5;
pub const CENC_STR_INLINE: u16 = 6;
pub const CENC_FLOAT_RAW: u16 = 7;
pub const CENC_LIST_LEN: u16 = 8;
pub const CENC_ALL_NULL: u16 = 9;
pub const CENC_BOOL_BITS: u16 = 10;
pub const CENC_NUM64: u16 = 11;
pub const CENC_NUM128: u16 = 12;
pub const CENC_UUID16: u16 = 13;
pub const CENC_INTERVAL16: u16 = 14;
pub const CENC_RLE: u16 = 15;
pub const CENC_ALP: u16 = 16;
pub const CENC_SCALE: u16 = 17;
pub const CENC_STR_VIEW: u16 = 18;
pub const CENC_TID_BLOCK: u16 = 19;
pub const CENC_FLOAT_BSS: u16 = 20;
pub const CENC_STR_FSST: u16 = 21;
pub const CENC_STR_BLOCK: u16 = 22;
pub const CENC_FIXED16: u16 = 23;
pub const CENC_KEY_PRESENT: u16 = 24;
pub const CENC_ALP_RD: u16 = 25;
pub const CENC_STR_PROMO: u16 = 26;

pub const DICT_GRANULE_MAX: usize = 65_536;
pub const DICT_PART_MAX: usize = 1 << 20;

/* ===================== Shared Internal Helpers ===================== */

#[inline]
pub const fn rup8(x: usize) -> usize {
    (x + 7) & !7
}

#[inline]
pub const fn bit_words(n: usize) -> usize {
    n.div_ceil(64)
}

pub use sift_abi::align::pad8;

#[inline]
pub fn put_u16_le(out: &mut Vec<u8>, x: u16) {
    out.extend_from_slice(&x.to_le_bytes());
}

#[inline]
pub fn put_u32_le(out: &mut Vec<u8>, x: u32) {
    out.extend_from_slice(&x.to_le_bytes());
}

#[inline]
pub fn put_u64_le(out: &mut Vec<u8>, x: u64) {
    out.extend_from_slice(&x.to_le_bytes());
}

#[inline]
pub fn put_i64_le(out: &mut Vec<u8>, x: i64) {
    out.extend_from_slice(&x.to_le_bytes());
}

#[inline]
pub fn read_u16_le(buf: &[u8], off: usize) -> Result<u16, SiftError> {
    sift_abi::bytes::try_u16_at(buf, off).ok_or_else(|| corrupt("truncated u16"))
}

#[inline]
pub fn read_u32_le(buf: &[u8], off: usize) -> Result<u32, SiftError> {
    sift_abi::bytes::try_u32_at(buf, off).ok_or_else(|| corrupt("truncated u32"))
}

#[inline]
pub fn read_u64_le(buf: &[u8], off: usize) -> Result<u64, SiftError> {
    sift_abi::bytes::try_u64_at(buf, off).ok_or_else(|| corrupt("truncated u64"))
}

#[inline]
pub fn read_i64_le(buf: &[u8], off: usize) -> Result<i64, SiftError> {
    Ok(read_u64_le(buf, off)? as i64)
}

#[inline]
pub fn corrupt(msg: impl Into<String>) -> SiftError {
    SiftError::corrupt_data(format!("sift granule: {}", msg.into()))
}

#[inline]
pub fn invalid(msg: impl Into<String>) -> SiftError {
    SiftError::invalid(msg)
}

#[inline]
pub fn granule_crc32c(data: &[u8]) -> u32 {
    crc32c(data)
}

/// Maps `CompressTier` and optional algorithm override to a `CcPolicy`
/// matching `sift_cc_policy_tier`.
pub fn cc_policy_tier(tier: CompressTier, alg: Option<CcAlg>) -> CcPolicy {
    let mut pol = CcPolicy::auto();
    if !tier.is_cold() {
        pol.explicit_encs = true;
        pol.encs = cc_tag_bit(CcTag::ForBit)
            | cc_tag_bit(CcTag::Delta)
            | cc_tag_bit(CcTag::Rle)
            | cc_tag_bit(CcTag::Alp);
        pol.alg = CcAlg::None;
    } else if matches!(alg, Some(CcAlg::None)) {
        pol.alg = CcAlg::None;
    } else if let Some(a) = alg {
        pol.mode = CcMode::Layer;
        pol.alg = a;
    } else if tier == CompressTier::ColdL2 {
        pol.mode = CcMode::Layer;
        pol.alg = CcAlg::Zstd;
    } else {
        pol.fast_decode = tier == CompressTier::WarmL1;
    }
    pol
}

pub(crate) fn host_alg_available<H: Host>(host: &H, alg: CcAlg) -> bool {
    let probe = [0u8; 16];
    let mut dst = [0u8; 96];
    let res = match alg {
        CcAlg::Lz4 => host.lz4_compress(&probe, &mut dst),
        CcAlg::Zstd => host.zstd_compress(&probe, 0, &mut dst),
        _ => return false,
    };
    !matches!(res, Err(e) if e.status() == SiftStatus::ErrUnsupported)
}

pub(crate) fn host_compress_bound(alg: CcAlg, n: usize) -> usize {
    const ZSTD_SMALL: usize = 128 * 1024;
    match alg {
        CcAlg::Lz4 => n.saturating_add(n / 255).saturating_add(16),
        CcAlg::Zstd => n
            .saturating_add(n >> 8)
            .saturating_add(ZSTD_SMALL.saturating_sub(n) >> 11)
            .saturating_add(64),
        _ => 0,
    }
}

pub(crate) fn host_compress<H: Host>(host: &H, alg: CcAlg, src: &[u8]) -> Option<Vec<u8>> {
    let cap = host_compress_bound(alg, src.len());
    if cap == 0 {
        return None;
    }
    let mut dst = vec![0u8; cap];
    let res = match alg {
        CcAlg::Lz4 => host.lz4_compress(src, &mut dst),
        CcAlg::Zstd => host.zstd_compress(src, 0, &mut dst),
        _ => return None,
    };
    match res {
        Ok(len) if len > 0 && len <= dst.len() => {
            dst.truncate(len);
            Some(dst)
        }
        _ => None,
    }
}

pub(crate) fn host_decompress<H: Host>(
    host: &H,
    alg: CcAlg,
    src: &[u8],
    dst: &mut [u8],
) -> Result<(), SiftError> {
    let res = match alg {
        CcAlg::Lz4 => host.lz4_decompress(src, dst),
        CcAlg::Zstd => host.zstd_decompress(src, dst),
        _ => {
            return Err(SiftError::unsupported(
                format!("unknown chunk compression algorithm {alg:?}"),
                "Install a release built with lz4 and zstd.",
            ));
        }
    };
    match res {
        Ok(()) => Ok(()),
        Err(e) if e.status() == SiftStatus::ErrUnsupported => Err(e),
        Err(_) => Err(corrupt("compressed stream does not inflate to its length")),
    }
}

pub(crate) fn resolve_wrap_alg<H: Host>(opt: &ChunkOpts<'_>, host: &H) -> Option<CcAlg> {
    if matches!(opt.alg, Some(CcAlg::None)) {
        return None;
    }
    if !opt.tier.is_cold() {
        return host_alg_available(host, CcAlg::Lz4).then_some(CcAlg::Lz4);
    }
    if let Some(a) = opt.alg {
        return host_alg_available(host, a).then_some(a);
    }
    if host_alg_available(host, CcAlg::Zstd) {
        Some(CcAlg::Zstd)
    } else if host_alg_available(host, CcAlg::Lz4) {
        Some(CcAlg::Lz4)
    } else {
        None
    }
}

#[inline]
pub const fn float_to_key(v: f64) -> i64 {
    f8_key(v)
}

#[inline]
pub const fn key_to_float(k: i64) -> f64 {
    f8_from_key(k)
}
