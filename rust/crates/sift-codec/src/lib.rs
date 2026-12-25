#![forbid(unsafe_code)]

//! Complete columnar codec suite (`sift-codec`) with bit-exact wire-format
//! parity against C `src/col/codec/`, `src/col/fsst.*`, and granule float/FSST
//! chunk codecs.
//!
//! Includes:
//! - `0xC5` integer & float cascade chunks (all 11 tags: `CONST`, `FORBIT`,
//!   `FORBYTE`, `DELTA`, `RLE`, `DICT`, `ALP`, `WRAP`, `SCALE`, `DELTA_BYTE`,
//!   `BSS`) with vertical 32-lane bitpacking and compressed filter pushdown
//! - Granule float codecs (`ALP` with NaN payload patches, `ALP-RD`, 8-plane `FLOAT_BSS`)
//! - `0xC6` string list & `0xC7` bit-vector codecs
//! - FSST symbol table training/encoding/decoding and `FSCP` 256-row checkpointed
//!   chunks with compressed equality / IN / prefix filtering
//! - Host-abstracted LZ4/Zstd compression via `sift_host::Host`

pub mod blob;
pub mod chunk;
pub mod float;
pub mod fsst;
pub mod kernels;
pub mod policy;

use sift_abi::SiftStatus;
use sift_host::{Host, SiftError};

pub use blob::{
    BitVecForm, CC_BITS_MAGIC, CC_STRS_MAGIC, decode_bits, decode_strs, encode_bits, encode_strs,
    strs_total_bytes,
};
pub use chunk::{CcChunk, CcInfo, CcKind, CcOrder, CcTag, encode_chunk};
pub use float::{
    ALP_RD_DICT, ALP_RD_MAX_LEFT, ALP_RD_MIN_LEFT, ALPRD_HAS_EXC, ALPRD_MAX_TZ, AlpChunk, AlpRd,
    CENC_ALP, CENC_ALP_RD, CENC_FLOAT_BSS, alp_patch_len, alprd_trailing_zeros, decode_float_bss,
    decode_float_bss_compressed, decode_float_bss_range, decode_float_bss_sel, encode_alp_chunk,
    encode_alprd, encode_float_bss, encode_float_bss_compressed, est_alp, est_alprd,
};
pub use fsst::{
    CENC_STR_FSST, FSST_BUCKETS, FSST_CHECKPOINT_MAGIC, FSST_CHECKPOINT_ROWS, FSST_ESCAPE,
    FSST_MAX_SYMBOLS, FSST_SAMPLE_BYTES, FSST_SLACK, FSST_SYMBOL_BYTES, FsstChunk, FsstTable,
    encode_fsst_chunk,
};
pub use policy::{
    CcAlg, CcMode, CcPolicy, CcScan, CcScanSum, CcScanTerms, cc_tag_bit, policy_for_column,
    policy_for_columns, scan_lz4, scan_terms, validate_policy_list,
};

/// `0xC5` chunk wire constants (`src/col/codec/codec.h`).
pub const CC_MAGIC: u8 = 0xC5;
pub const CC_VERSION: u8 = 1;
pub const CC_HDRLEN: usize = 24;
pub const CC_NHDR: usize = 16;
pub const CC_TRAILER: usize = 8;
pub const CC_MAXDEPTH: u32 = 4;
pub const CC_MAXROWS: u32 = 1 << 24;
pub const CCF_OFF32: u8 = 0x01;

pub const CC_ALP_EMAX_F8: usize = 18;
pub const CC_ALP_EMAX_F4: usize = 10;

pub const CC_UPGRADE_HINT: &str = "Install, on every node that reads the index, the pg_sift release that wrote it (built with lz4 and zstd when a compression algorithm is missing).";

/// Exact decimal powers of 10 as IEEE-754 `f64` (`sift_cc_p10`).
pub const P10_F8: [f64; 19] = [
    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16,
    1e17, 1e18,
];

/// Exact decimal powers of 10 as IEEE-754 `f32` (`sift_cc_p10f`).
pub const P10_F4: [f32; 11] = [1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10];

/// Order-preserving 64-bit float key (`sift_col_f8_key`).
///
/// Preserves `-0.0` (`-1`) vs `+0.0` (`0`); folds all NaNs to canonical quiet
/// NaN above `+Inf`.
#[inline]
pub const fn f8_key(f: f64) -> i64 {
    let b: u64 = if f.is_nan() {
        0x7FF8_0000_0000_0000
    } else {
        f.to_bits()
    };
    let mask = ((b as i64) >> 63) as u64 >> 1;
    (b ^ mask) as i64
}

/// Inverse of [`f8_key`] (`sift_col_f8_from_key`).
#[inline]
pub const fn f8_from_key(key: i64) -> f64 {
    let mask = (key >> 63) as u64 >> 1;
    f64::from_bits((key as u64) ^ mask)
}

/// Fibonacci 64-bit mixer (`sift_fib64`).
#[inline]
pub const fn fib64(x: u64) -> u64 {
    x.wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

const HASH_K1: u64 = 0x9E37_79B1_85EB_CA87;
const HASH_K2: u64 = 0xC2B2_AE3D_27D4_EB4F;
const HASH_K3: u64 = 0x27D4_EB2F_1656_67C5;

#[inline]
fn hash_mix(h: u64, w: u64) -> u64 {
    h.wrapping_add(w.wrapping_mul(HASH_K2))
        .rotate_left(31)
        .wrapping_mul(HASH_K1)
}

#[inline]
fn hash_load_tail(p: &[u8]) -> u64 {
    let n = p.len();
    if n >= 4 {
        let lo = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
        let hi = u32::from_le_bytes([p[n - 4], p[n - 3], p[n - 2], p[n - 1]]);
        u64::from(lo) | (u64::from(hi) << (8 * (n - 4)))
    } else {
        u64::from(p[0])
            | (u64::from(p[n / 2]) << (8 * (n / 2)))
            | (u64::from(p[n - 1]) << (8 * (n - 1)))
    }
}

/// Exact 64-bit checksum/term hash matching `sift_term_hash64` (`bm25/analyze/analyze.c`).
pub fn term_hash64(data: &[u8]) -> u64 {
    let mut h = HASH_K3 ^ (data.len() as u64).wrapping_mul(HASH_K1);
    let chunks = data.chunks_exact(8);
    let rem = chunks.remainder();
    for c in chunks {
        let w = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
        h = hash_mix(h, w);
    }
    if !rem.is_empty() {
        h = hash_mix(h, hash_load_tail(rem));
    }
    fmix64(h)
}

/// Exact 32-bit chunk trailer checksum matching `sift_term_hash` (`bm25/analyze/analyze.c`).
#[inline]
pub fn term_hash(data: &[u8]) -> u32 {
    (term_hash64(data) >> 32) as u32
}

#[inline]
pub(crate) fn pad8(out: &mut Vec<u8>) {
    let rem = out.len() & 7;
    if rem != 0 {
        out.resize(out.len() + (8 - rem), 0);
    }
}

#[inline]
pub(crate) fn put_u32_le(out: &mut Vec<u8>, x: u32) {
    out.extend_from_slice(&x.to_le_bytes());
}

#[inline]
pub(crate) fn put_i64_le(out: &mut Vec<u8>, x: i64) {
    out.extend_from_slice(&x.to_le_bytes());
}

#[inline]
pub(crate) fn read_u16_le(buf: &[u8], off: usize) -> Result<u16, SiftError> {
    let slice = buf
        .get(off..off + 2)
        .ok_or_else(|| corrupt("truncated u16"))?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

#[inline]
pub(crate) fn read_u32_le(buf: &[u8], off: usize) -> Result<u32, SiftError> {
    let slice = buf
        .get(off..off + 4)
        .ok_or_else(|| corrupt("truncated u32"))?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

#[inline]
pub(crate) fn read_i64_le(buf: &[u8], off: usize) -> Result<i64, SiftError> {
    let slice = buf
        .get(off..off + 8)
        .ok_or_else(|| corrupt("truncated i64"))?;
    Ok(i64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

#[inline]
pub(crate) fn corrupt(msg: impl Into<String>) -> SiftError {
    SiftError::CorruptData {
        msg: format!("invalid column chunk: {}", msg.into()),
        detail: String::new(),
    }
}

#[inline]
pub(crate) fn colz_bound(alg: CcAlg, n: usize) -> usize {
    match alg {
        CcAlg::Lz4 => n.saturating_add(n / 255).saturating_add(16),
        CcAlg::Zstd => {
            let margin = if n < 128 * 1024 {
                (128 * 1024 - n) >> 11
            } else {
                0
            };
            n.saturating_add(n >> 8)
                .saturating_add(margin)
                .saturating_add(64)
        }
        _ => 0,
    }
}

pub(crate) fn colz_available<H: Host>(host: &H, alg: CcAlg) -> bool {
    let probe = [0u8; 16];
    let mut dst = [0u8; 96];
    let res = match alg {
        CcAlg::Lz4 => host.lz4_compress(&probe, &mut dst),
        CcAlg::Zstd => host.zstd_compress(&probe, 0, &mut dst),
        _ => return false,
    };
    !matches!(res, Err(e) if e.status() == SiftStatus::ErrUnsupported)
}

pub(crate) fn check_policy_host<H: Host>(pol: CcPolicy, host: &H) -> Result<(), SiftError> {
    if matches!(pol.mode, CcMode::Layer) && !colz_available(host, pol.alg) {
        let (name, hint) = if pol.alg == CcAlg::Lz4 {
            (
                "lz4",
                "Install the library and rebuild without SIFT_NO_LZ4.",
            )
        } else {
            (
                "zstd",
                "Install the library and rebuild without SIFT_NO_ZSTD.",
            )
        };
        return Err(SiftError::unsupported(
            format!("compression {name} is not available in this build"),
            hint,
        ));
    }
    Ok(())
}

pub(crate) fn colz_compress_into<H: Host>(
    host: &H,
    alg: CcAlg,
    level: i32,
    src: &[u8],
    dst: &mut Vec<u8>,
) -> Option<usize> {
    let cap = colz_bound(alg, src.len());
    if cap == 0 {
        return None;
    }
    if dst.len() < cap {
        dst.resize(cap, 0);
    }
    let res = match alg {
        CcAlg::Lz4 => host.lz4_compress(src, &mut dst[..cap]),
        CcAlg::Zstd => host.zstd_compress(src, level, &mut dst[..cap]),
        _ => return None,
    };
    match res {
        Ok(len) if len > 0 && len <= cap => Some(len),
        Ok(_) | Err(_) => None,
    }
}

pub(crate) fn colz_compress<H: Host>(
    host: &H,
    alg: CcAlg,
    level: i32,
    src: &[u8],
) -> Result<Option<Vec<u8>>, SiftError> {
    let mut dst = Vec::new();
    match colz_compress_into(host, alg, level, src, &mut dst) {
        Some(len) => {
            dst.truncate(len);
            Ok(Some(dst))
        }
        None => Ok(None),
    }
}

pub(crate) fn colz_decompress<H: Host>(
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
                format!("unknown compression algorithm {alg:?}"),
                CC_UPGRADE_HINT,
            ));
        }
    };
    match res {
        Ok(()) => Ok(()),
        Err(e) if e.status() == SiftStatus::ErrUnsupported => Err(e),
        Err(_) => Err(corrupt("compressed stream is damaged")),
    }
}

/// MurmurHash3 64-bit finalizer (`sift_fmix64`).
#[inline]
pub const fn fmix64(mut x: u64) -> u64 {
    x ^= x >> 33;
    x = x.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    x ^= x >> 33;
    x = x.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
    x ^ (x >> 33)
}
