#![forbid(unsafe_code)]

//! Columnar granules (`GRN2`), 256-row framed chunks (`SIFT_ENC_FRAMED`),
//! partial-frame lazy I/O, compressed filter pushdown (`cfilt`), and `SKP2`
//! skip indexes with 100% wire-format parity against C `src/col/granule/` and
//! `src/col/skip/`.

pub mod cfilt;
pub mod enc;
pub mod filter;
pub mod granule_algo;
pub mod part;
pub mod skip;
pub mod tid;
pub mod types;
pub mod vec;

use sift_abi::SiftStatus;
use sift_codec::{CcAlg, CcMode, CcPolicy, CcTag, cc_tag_bit};
use sift_host::{Host, SiftError};

pub use cfilt::{CfKind, CfResult, CfStats, CfTest, cf_bool, filter_cc_live, set_i64_keys};
pub use filter::{ColDef, ColOp, ColPred, ColStore, PredVal};
pub use skip::{
    SKIP_BLOOM_MAX_PROBES, SKIP_DECL_BLOOM, SKIP_DECL_TRIGRAM, SKIP_DESC_EXPLICIT, SKIP_DICT_MAX,
    SKIP_EXACT_HASHES, SKIP_EXACT_MAX, SKIP_FILTER_MIN_ROWS, SKIP_GRAN_EMPTY, SKIP_GRAN_NONE,
    SKIP_GRAN_PRESENT, SKIP_MAGIC, SKIP_NKINDS, SKIP_SATURATED_PCT, SKIP_SPAN,
    SKIP_TRIGRAM_MAX_BLOCKS, SKIP_TRIGRAM_SATURATE, SKIP_VERSION, SkipColDesc, SkipIndexHeader,
    SkipIndexReader, SkipIntBitset64, SkipKind, skip_decl_take, skip_hash_bytes, skip_hash_i64,
    skip_hash_trigram, skip_param_joins, skip_trigram,
};
pub use types::{ChunkOpts, ChunkRef, ColKind, CompressTier, key_row_present};
pub use vec::{SIFT_VEC_LEN, SIFT_VEC_WORDS};

/* ===================== Wire Format Constants ===================== */

pub const GRANULE_ROWS: usize = 8192;
pub const GRANULE_HDR_PREFIX: usize = 16;
pub const CHUNK_REF_SIZE: usize = 16;
pub const GRANULE_DESC_SIZE: usize = 64;
pub(crate) const CHUNK_FRAME_HDR_SIZE: usize = 8;

pub(crate) const FRAME_ROWS: usize = 256;

pub const GDESC_ALL_FROZEN: u16 = 1 << 0;

pub const ENC_NULL_SPARSE: u16 = 0x0100;
pub const ENC_PART_DICT: u16 = 0x0200;
pub const ENC_NONNULL_SPARSE: u16 = 0x0400;
pub(crate) const ENC_KEY_ALL_PRESENT: u16 = 0x0800;
pub(crate) const ENC_KEY_ALL_ABSENT: u16 = 0x1000;
pub(crate) const ENC_KEY_EQ_VALID: u16 = 0x2000;
pub(crate) const ENC_KEY_HAS_MASK: u16 = 0x4000;
pub(crate) const ENC_KEY_ANY: u16 =
    ENC_KEY_ALL_PRESENT | ENC_KEY_ALL_ABSENT | ENC_KEY_EQ_VALID | ENC_KEY_HAS_MASK;
pub const ENC_FRAMED: u16 = 0x8000;

pub(crate) const CHUNK_ALL_VALID: u16 = 1 << 0;
pub(crate) const CHUNK_ALL_NULL: u16 = 1 << 1;
pub(crate) const CHUNK_HAS_KINDS: u16 = 1 << 2;
pub const CHUNK_COMPRESSED: u16 = 1 << 3;
pub(crate) const CHUNK_HAS_OVERFLOW: u16 = 1 << 4;
pub(crate) const CHUNK_ELEMS: u16 = 1 << 5;

pub(crate) const COLTAG_UNKNOWN: u8 = sift_abi::col::SIFT_COLTAG_UNKNOWN;
pub const COLTAG_NONE: u8 = sift_abi::col::SIFT_COLTAG_NONE;
pub const COLTAG_JNULL: u8 = sift_abi::col::SIFT_COLTAG_JNULL;
pub const COLTAG_OBJECT: u8 = sift_abi::col::SIFT_COLTAG_OBJECT;

pub const CENC_INT_FOR: u16 = 2;
pub const CENC_INT_DELTA: u16 = 3;
pub const CENC_INT_CONST: u16 = 4;
pub const CENC_DICT_CODE: u16 = 5;
pub const CENC_FLOAT_RAW: u16 = 7;
pub const CENC_LIST_LEN: u16 = 8;
pub const CENC_ALL_NULL: u16 = 9;
pub const CENC_BOOL_BITS: u16 = 10;
pub const CENC_NUM64: u16 = 11;
pub const CENC_RLE: u16 = 15;
pub const CENC_ALP: u16 = 16;
pub const CENC_STR_VIEW: u16 = 18;
pub const CENC_TID_BLOCK: u16 = 19;
pub const CENC_FLOAT_BSS: u16 = 20;
pub const CENC_STR_FSST: u16 = 21;
pub const CENC_STR_BLOCK: u16 = 22;
pub const CENC_FIXED16: u16 = 23;
pub const CENC_KEY_PRESENT: u16 = 24;
pub const CENC_ALP_RD: u16 = 25;

/* ===================== Shared Internal Helpers ===================== */

#[inline]
pub(crate) const fn rup8(x: usize) -> usize {
    (x + 7) & !7
}

#[inline]
pub(crate) const fn bit_words(n: usize) -> usize {
    n.div_ceil(64)
}

pub use sift_abi::align::pad8;

#[inline]
pub(crate) fn put_u16_le(out: &mut Vec<u8>, x: u16) {
    out.extend_from_slice(&x.to_le_bytes());
}

#[inline]
pub(crate) fn put_u32_le(out: &mut Vec<u8>, x: u32) {
    out.extend_from_slice(&x.to_le_bytes());
}

#[inline]
pub(crate) fn read_u16_le(buf: &[u8], off: usize) -> Result<u16, SiftError> {
    sift_abi::bytes::try_u16_at(buf, off).ok_or_else(|| corrupt("truncated u16"))
}

#[inline]
pub(crate) fn read_u32_le(buf: &[u8], off: usize) -> Result<u32, SiftError> {
    sift_abi::bytes::try_u32_at(buf, off).ok_or_else(|| corrupt("truncated u32"))
}

#[inline]
pub(crate) fn read_u64_le(buf: &[u8], off: usize) -> Result<u64, SiftError> {
    sift_abi::bytes::try_u64_at(buf, off).ok_or_else(|| corrupt("truncated u64"))
}

#[inline]
pub(crate) fn read_i64_le(buf: &[u8], off: usize) -> Result<i64, SiftError> {
    Ok(read_u64_le(buf, off)? as i64)
}

#[inline]
pub(crate) fn corrupt(msg: impl Into<String>) -> SiftError {
    SiftError::corrupt_data(format!("sift granule: {}", msg.into()))
}

/// Maps `CompressTier` and optional algorithm override to a `CcPolicy`
/// matching `sift_cc_policy_tier`.
pub(crate) fn cc_policy_tier(tier: CompressTier, alg: Option<CcAlg>) -> CcPolicy {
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
