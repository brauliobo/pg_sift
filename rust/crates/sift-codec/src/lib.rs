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
pub mod fsst_c_table;
pub mod kernels;
pub mod policy;

use sift_abi::SiftStatus;
use sift_host::{Host, SiftError};

pub use blob::{CC_STRS_MAGIC, decode_bits, decode_strs, encode_bits, encode_strs, strs_total_bytes};
pub use chunk::{CcChunk, CcInfo, CcKind, CcTag, encode_chunk};
pub use float::{AlpChunk, AlpRd, alprd_trailing_zeros, est_alp, est_alprd};
pub use fsst::{FSST_BUCKETS, FSST_ESCAPE, FSST_MAX_SYMBOLS, FSST_SLACK, FSST_SYMBOL_BYTES, FsstTable};
pub use policy::{
    CcAlg, CcMode, CcPolicy, CcScan, CcScanSum, cc_tag_bit, policy_for_columns, scan_lz4, scan_terms,
    validate_policy_list,
};

/// `0xC5` chunk wire constants (`src/col/hll.h`).
pub const CC_MAGIC: u8 = 0xC5;
pub const CC_VERSION: u8 = 1;
pub const CC_HDRLEN: usize = 24;
pub const CC_NHDR: usize = 16;
pub const CC_TRAILER: usize = 8;
pub(crate) const CC_MAXDEPTH: u32 = 4;
pub const CC_MAXROWS: u32 = 1 << 24;
pub(crate) const CCF_OFF32: u8 = 0x01;

pub(crate) const CC_ALP_EMAX_F8: usize = 18;
pub(crate) const CC_ALP_EMAX_F4: usize = 10;

pub const CC_UPGRADE_HINT: &str = "Install, on every node that reads the index, the pg_sift release that wrote it (built with lz4 and zstd when a compression algorithm is missing).";

/// Exact decimal powers of 10 as IEEE-754 `f64` (`sift_cc_p10`).
pub const P10_F8: [f64; 19] =
    [1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16, 1e17, 1e18];

/// Exact decimal powers of 10 as IEEE-754 `f32` (`sift_cc_p10f`).
pub const P10_F4: [f32; 11] = [1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10];

/// Order-preserving 64-bit float key (`sift_col_f8_key`).
///
/// Preserves `-0.0` (`-1`) vs `+0.0` (`0`); folds all NaNs to canonical quiet
/// NaN above `+Inf`.
#[inline]
pub const fn f8_key(f: f64) -> i64 {
    let b: u64 = if f.is_nan() { 0x7FF8_0000_0000_0000 } else { f.to_bits() };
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

pub(crate) use sift_abi::hash::term_hash;

pub(crate) use sift_abi::align::pad8;
pub(crate) use sift_abi::bytes::{push_i64_le as put_i64_le, push_u32_le as put_u32_le};

#[inline]
pub(crate) fn read_u16_le(buf: &[u8], off: usize) -> Result<u16, SiftError> {
    sift_abi::bytes::try_u16_at(buf, off).ok_or_else(|| corrupt("truncated u16"))
}

#[inline]
pub(crate) fn read_u32_le(buf: &[u8], off: usize) -> Result<u32, SiftError> {
    sift_abi::bytes::try_u32_at(buf, off).ok_or_else(|| corrupt("truncated u32"))
}

#[inline]
pub(crate) fn read_i64_le(buf: &[u8], off: usize) -> Result<i64, SiftError> {
    sift_abi::bytes::try_i64_at(buf, off).ok_or_else(|| corrupt("truncated i64"))
}

#[inline]
pub(crate) fn corrupt(msg: impl Into<String>) -> SiftError {
    SiftError::corrupt_data(format!("invalid column chunk: {}", msg.into()))
}

#[inline]
pub fn colz_bound(alg: CcAlg, n: usize) -> usize {
    match alg {
        CcAlg::Lz4 => n.saturating_add(n / 255).saturating_add(16),
        CcAlg::Zstd => {
            let margin = if n < 128 * 1024 { (128 * 1024 - n) >> 11 } else { 0 };
            n.saturating_add(n >> 8).saturating_add(margin).saturating_add(64)
        }
        _ => 0,
    }
}

pub fn colz_available<H: Host>(host: &H, alg: CcAlg) -> bool {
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
            ("lz4", "Install the library and rebuild without SIFT_NO_LZ4.")
        } else {
            ("zstd", "Install the library and rebuild without SIFT_NO_ZSTD.")
        };
        return Err(SiftError::unsupported(format!("compression {name} is not available in this build"), hint));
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

pub(crate) fn colz_decompress<H: Host>(host: &H, alg: CcAlg, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
    let res = match alg {
        CcAlg::Lz4 => host.lz4_decompress(src, dst),
        CcAlg::Zstd => host.zstd_decompress(src, dst),
        _ => {
            return Err(SiftError::unsupported(format!("unknown compression algorithm {alg:?}"), CC_UPGRADE_HINT));
        }
    };
    match res {
        Ok(()) => Ok(()),
        Err(e) if e.status() == SiftStatus::ErrUnsupported => Err(e),
        Err(_) => Err(corrupt("compressed stream is damaged")),
    }
}

pub use sift_abi::hash::fmix64;
