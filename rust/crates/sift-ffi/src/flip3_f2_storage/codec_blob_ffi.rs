//! C-ABI FFI exports for `0xC6` string list and `0xC7` bit-vector blobs
//! (`src/col/codec/blob.c`), backed by `sift-codec::blob` + `CAbiHost`
//! (with `sift_colz_*_zdict` for zstd-dictionary string lists).

#[cfg(feature = "host-pg")]
use crate::r3_col_ffi::compress::{
    sift_colz_available, sift_colz_bound, sift_colz_compress_zdict, sift_colz_decompress_zdict,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_codec::{
    CC_MAXROWS, CC_STRS_MAGIC, CC_UPGRADE_HINT, CC_VERSION, CcPolicy, CcScan, decode_bits,
    decode_strs, encode_bits, encode_strs, strs_total_bytes,
};
use sift_host::SiftError;

use crate::c_host::CAbiHost;
use crate::codec_policy::SiftCcPolicy;
use crate::ffi_guard;
use crate::flip3_f2_storage::codec_ffi::export_vec_buf;
use crate::flip3_f2_storage::corrupt_data;

const CC_ALG_ZSTD: c_int = 2;
const CC_ALG_ZSTD_DICT: u32 = 3;
const CC_STRS_HDR_WORD: u32 = (CC_STRS_MAGIC as u32) | ((CC_VERSION as u32) << 8);
const MAX_ALLOC_SIZE: u64 = 0x3FFF_FFFF;

#[inline]
fn colz_zstd_available() -> bool {
    #[cfg(feature = "host-pg")]
    {
        sift_colz_available(CC_ALG_ZSTD)
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = CC_ALG_ZSTD;
        false
    }
}

#[inline]
unsafe fn colz_compress_zdict_buf(cdict: *const c_void, src: &[u8]) -> Option<Vec<u8>> {
    #[cfg(feature = "host-pg")]
    {
        let total = src.len();
        let cap = sift_colz_bound(CC_ALG_ZSTD, total);
        let mut zbuf = vec![0u8; cap.max(1)];
        // SAFETY: `cdict` is a valid zstd cdict handle; `src` and `zbuf` have valid sizes.
        let zlen = unsafe {
            sift_colz_compress_zdict(
                cdict,
                src.as_ptr().cast::<c_void>(),
                total,
                zbuf.as_mut_ptr().cast::<c_void>(),
                cap,
            )
        };
        if zlen == 0 || (zlen as u64) >= (total as u64) * 95 / 100 {
            return None;
        }
        zbuf.truncate(zlen);
        Some(zbuf)
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (cdict, src);
        None
    }
}

#[inline]
unsafe fn colz_decompress_zdict_buf(ddict: *const c_void, src: &[u8], dst: &mut [u8]) -> bool {
    #[cfg(feature = "host-pg")]
    {
        if ddict.is_null() {
            return false;
        }
        // SAFETY: `ddict` checked non-null; `src` and `dst` are valid byte slices.
        unsafe {
            sift_colz_decompress_zdict(
                ddict,
                src.as_ptr().cast::<c_void>(),
                src.len(),
                dst.as_mut_ptr().cast::<c_void>(),
                dst.len(),
            )
        }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (ddict, src, dst);
        false
    }
}

/// C-ABI mirror of `SiftCcScan` in `src/col/codec/codec.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftCcScan {
    pub seen: bool,
    pub lz4: bool,
    pub raw: f64,
    pub z: f64,
    pub l: f64,
}

#[inline]
const fn rup8(x: usize) -> usize {
    (x + 7) & !7
}

#[inline]
fn pad8(out: &mut Vec<u8>) {
    let rem = out.len() & 7;
    if rem != 0 {
        out.resize(out.len() + (8 - rem), 0);
    }
}

#[inline]
fn read_u32_le(b: &[u8], off: usize) -> Result<u32, SiftError> {
    if off + 4 > b.len() {
        return Err(corrupt_data("invalid column chunk: bad string list header"));
    }
    Ok(u32::from_le_bytes([
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
    ]))
}

/// Encodes a `0xC6` string list blob (with optional zstd dictionary `cdict`).
///
/// When `cdict` is non-null, sets `*used_dict_out = true` and emits a blob only
/// if dictionary compression saves at least 5%; otherwise sets `*used_dict_out = false`
/// and emits an empty output.
///
/// # Safety
/// `off` holds `n + 1` u32s when `n > 0`; `bytes` holds up to `off[n]` readable bytes;
/// `pol` is null or valid; `scan` is null or writable; `out_*` are writable.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cc_encode_strs(
    off: *const u32,
    bytes: *const c_char,
    n: u32,
    pol: *const SiftCcPolicy,
    scan: *mut CSiftCcScan,
    cdict: *const c_void,
    used_dict_out: *mut bool,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
    out_cap: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if !used_dict_out.is_null() {
            // SAFETY: caller guarantees `used_dict_out` is writable.
            unsafe { *used_dict_out = false };
        }
        let policy = if pol.is_null() {
            CcPolicy::auto()
        } else {
            // SAFETY: caller guarantees `pol` is valid.
            CcPolicy::from(unsafe { *pol })
        };
        let offsets: Vec<u32> = if n == 0 {
            vec![0u32]
        } else {
            // SAFETY: caller guarantees `off` holds `n + 1` u32s.
            unsafe { slice::from_raw_parts(off, n as usize + 1) }.to_vec()
        };
        let base_off = offsets[0] as usize;
        let end_off = offsets[n as usize] as usize;
        let total = end_off.saturating_sub(base_off);
        let byte_slice: &[u8] = {
            // SAFETY: caller guarantees `bytes` is readable up to `off[n]`.
            unsafe { crate::guard::opt_slice(bytes.cast::<u8>(), end_off) }
        };

        if !cdict.is_null() {
            if total == 0 {
                // SAFETY: caller guarantees `out_*` are writable.
                unsafe { export_vec_buf(Vec::new(), out_ptr, out_len, out_cap) };
                return Ok(());
            }
            let src = &byte_slice[base_off..end_off];
            // SAFETY: `cdict` is a valid zstd cdict handle provided by caller.
            let Some(zbuf) = (unsafe { colz_compress_zdict_buf(cdict, src) }) else {
                // SAFETY: caller guarantees `out_*` are writable.
                unsafe { export_vec_buf(Vec::new(), out_ptr, out_len, out_cap) };
                return Ok(());
            };
            let zlen = zbuf.len();
            // Encode the lengths node with `policy` via `sift-codec::encode_strs`
            // on a zero-copy dummy payload, then splice in the zstd-dict body.
            let mut out = Vec::new();
            encode_strs(&mut out, &offsets, byte_slice, &policy, None, &CAbiHost)?;
            let ll = read_u32_le(&out, 8)? as usize;
            out.truncate(16 + ll);
            out.extend_from_slice(&CC_ALG_ZSTD_DICT.to_le_bytes());
            out.extend_from_slice(&(zlen as u32).to_le_bytes());
            out.extend_from_slice(&zbuf);
            pad8(&mut out);
            if !used_dict_out.is_null() {
                // SAFETY: caller guarantees `used_dict_out` is writable.
                unsafe { *used_dict_out = true };
            }
            // SAFETY: caller guarantees `out_*` are writable.
            unsafe { export_vec_buf(out, out_ptr, out_len, out_cap) };
            return Ok(());
        }

        let mut out = Vec::new();
        let mut sc = CcScan::default();
        let sc_opt = if scan.is_null() { None } else { Some(&mut sc) };
        encode_strs(&mut out, &offsets, byte_slice, &policy, sc_opt, &CAbiHost)?;
        if !scan.is_null() {
            // SAFETY: caller guarantees `scan` is writable.
            unsafe {
                ptr::write(
                    scan,
                    CSiftCcScan {
                        seen: sc.seen,
                        lz4: sc.lz4,
                        raw: sc.raw,
                        z: sc.z,
                        l: sc.l,
                    },
                );
            }
        }
        // SAFETY: caller guarantees `out_*` are writable.
        unsafe { export_vec_buf(out, out_ptr, out_len, out_cap) };
        Ok(())
    })
}

/// Validates a `0xC6` string list header and returns its raw byte length (`sift_cc_strs_bytes`).
///
/// # Safety
/// `blob` holds `len` readable bytes; `total_out` is writable; `err` is null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cc_strs_bytes(
    blob: *const u8,
    len: usize,
    n: u32,
    total_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if blob.is_null() || ((blob as usize) & 7) != 0 {
            return Err(corrupt_data("invalid column chunk: bad string list header"));
        }
        // SAFETY: caller guarantees `blob` holds `len` readable bytes.
        let raw = unsafe { slice::from_raw_parts(blob, len) };
        let total = strs_total_bytes(raw, n)?;
        if u64::from(total) + 1 > MAX_ALLOC_SIZE {
            return Err(corrupt_data("invalid column chunk: bad string list sizes"));
        }
        if !total_out.is_null() {
            // SAFETY: caller guarantees `total_out` is writable.
            unsafe { *total_out = total };
        }
        Ok(())
    })
}

/// Decodes a `0xC6` string list (including zstd dictionary form) directly into
/// caller-provided `off[0..=n]` and `bytes[0..total+1]` buffers.
///
/// # Safety
/// `blob` holds `len` bytes; `off` holds `n + 1` writable u32s; `bytes` holds
/// `cap` writable bytes (must be `>= total + 1`); `ddict` is null or valid zstd ddict.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cc_decode_strs_into(
    blob: *const u8,
    len: usize,
    n: u32,
    ddict: *const c_void,
    off: *mut u32,
    bytes: *mut c_char,
    cap: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if blob.is_null() || ((blob as usize) & 7) != 0 || len < 24 || (len & 7) != 0 {
            return Err(corrupt_data("invalid column chunk: bad string list header"));
        }
        // SAFETY: caller guarantees `blob` holds `len` readable bytes.
        let raw = unsafe { slice::from_raw_parts(blob, len) };
        if read_u32_le(raw, 0)? != CC_STRS_HDR_WORD {
            return Err(corrupt_data("invalid column chunk: bad string list header"));
        }
        let declared_n = read_u32_le(raw, 4)?;
        let ll = read_u32_le(raw, 8)? as usize;
        let total = read_u32_le(raw, 12)?;
        if declared_n != n
            || n > CC_MAXROWS
            || (ll & 7) != 0
            || ll.checked_add(24).is_none_or(|x| x > len)
            || u64::from(total) + 1 > MAX_ALLOC_SIZE
        {
            return Err(corrupt_data("invalid column chunk: bad string list sizes"));
        }
        if (total as usize) + 1 > cap {
            return Err(corrupt_data(
                "invalid column chunk: string list exceeds its output buffer",
            ));
        }
        let pos = 16 + ll;
        let form = read_u32_le(raw, pos)?;
        let clen = read_u32_le(raw, pos + 4)? as usize;
        let data_pos = pos + 8;
        if data_pos.checked_add(rup8(clen)) != Some(len) {
            return Err(corrupt_data(
                "invalid column chunk: string list length does not match",
            ));
        }

        let (dec_off, dec_bytes) = if form == CC_ALG_ZSTD_DICT {
            if !colz_zstd_available() {
                return Err(SiftError::unsupported(
                    "string list uses zstd dictionary compression, which this build does not provide",
                    CC_UPGRADE_HINT,
                ));
            }
            let mut raw_bytes = vec![0u8; total as usize];
            if total > 0 {
                // SAFETY: `ddict` validated inside helper; slices are valid for `clen` and `total`.
                let ok = unsafe {
                    colz_decompress_zdict_buf(
                        ddict,
                        &raw[data_pos..data_pos + clen],
                        &mut raw_bytes,
                    )
                };
                if !ok {
                    return Err(corrupt_data(
                        "invalid column chunk: string bytes of a part dictionary are damaged or the part has none",
                    ));
                }
            } else if ddict.is_null() {
                return Err(corrupt_data(
                    "invalid column chunk: string bytes of a part dictionary are damaged or the part has none",
                ));
            }
            // Splice raw bytes back into a form=0 `0xC6` buffer so `sift-codec::decode_strs`
            // validates the lengths node and offset sum identically.
            let mut synthetic = Vec::with_capacity(data_pos + rup8(total as usize));
            synthetic.extend_from_slice(&raw[..pos]);
            synthetic.extend_from_slice(&0u32.to_le_bytes());
            synthetic.extend_from_slice(&total.to_le_bytes());
            synthetic.extend_from_slice(&raw_bytes);
            pad8(&mut synthetic);
            decode_strs(&synthetic, n, &CAbiHost)?
        } else {
            decode_strs(raw, n, &CAbiHost)?
        };

        // SAFETY: caller guarantees `off` has `n + 1` writable u32s.
        unsafe { slice::from_raw_parts_mut(off, n as usize + 1) }.copy_from_slice(&dec_off);
        // SAFETY: caller guarantees `bytes` has `>= total + 1` writable bytes.
        let dst_bytes =
            unsafe { slice::from_raw_parts_mut(bytes.cast::<u8>(), total as usize + 1) };
        dst_bytes[..total as usize].copy_from_slice(&dec_bytes);
        dst_bytes[total as usize] = 0;
        Ok(())
    })
}

/// Encodes a `0xC7` bit vector blob.
///
/// # Safety
/// `words` holds `ceil(nbits/64)` readable u64s; `pol` is null or valid; `out_*` are writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cc_encode_bits(
    words: *const u64,
    nbits: u32,
    pol: *const SiftCcPolicy,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
    out_cap: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nw = (nbits as usize).div_ceil(64);
        let word_slice = {
            // SAFETY: caller guarantees `words` holds `ceil(nbits/64)` readable u64s.
            unsafe { crate::guard::opt_slice(words, nw) }
        };
        let policy = if pol.is_null() {
            CcPolicy::auto()
        } else {
            // SAFETY: caller guarantees `pol` is valid.
            CcPolicy::from(unsafe { *pol })
        };
        let mut out = Vec::new();
        let _ = encode_bits(&mut out, word_slice, nbits, &policy, &CAbiHost)?;
        // SAFETY: caller guarantees `out_*` are writable.
        unsafe { export_vec_buf(out, out_ptr, out_len, out_cap) };
        Ok(())
    })
}

/// Decodes a `0xC7` bit vector blob into `words[0..ceil(nbits/64))`.
///
/// # Safety
/// `blob` holds `len` readable bytes; `words` holds `ceil(nbits/64)` writable u64s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cc_decode_bits(
    blob: *const u8,
    len: usize,
    nbits: u32,
    words: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if blob.is_null() || ((blob as usize) & 7) != 0 {
            return Err(corrupt_data("invalid column chunk: bad bit vector header"));
        }
        // SAFETY: caller guarantees `blob` holds `len` readable bytes.
        let raw = unsafe { slice::from_raw_parts(blob, len) };
        let nw = (nbits as usize).div_ceil(64);
        let dst = if nw == 0 {
            &mut [][..]
        } else {
            // SAFETY: caller guarantees `words` holds `ceil(nbits/64)` writable u64s.
            unsafe { slice::from_raw_parts_mut(words, nw) }
        };
        decode_bits(raw, nbits, dst, &CAbiHost)
    })
}
