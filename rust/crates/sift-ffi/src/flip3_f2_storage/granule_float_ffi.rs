//! C-ABI FFI exports for granule float codecs (`enc_alp.c`, `dec_alp.c`, `dec_alprd.c`),
//! backed by `sift-codec::float` + `CAbiHost`.

use core::ffi::c_int;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_codec::{AlpChunk, AlpRd, est_alp, f8_from_key};

use crate::c_host::CAbiHost;
use crate::ffi_guard;
use crate::flip3_f2_storage::codec_ffi::export_vec_buf;
use crate::flip3_f2_storage::corrupt_data;

/// C-ABI mirror of `SiftAlpRd` in `src/col/granule/int.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAlpRd {
    pub codes: *const u8,
    pub rights: *const u8,
    pub exc: *const u8,
    pub clen: u64,
    pub rlen: u64,
    pub nn: u32,
    pub n_exc: u32,
    pub nd: c_int,
    pub rb: c_int,
    pub tz: c_int,
    pub dict: [u16; 8],
}

#[inline]
fn alp_patched(v: f64, key: i64) -> bool {
    v.is_nan() && v.to_bits() != f8_from_key(key).to_bits()
}

/// Counts NaNs whose payload differs from the canonical key NaN (`sift_alp_npatch`).
///
/// # Safety
/// `vals` and `keys` must hold `nn` readable entries when `nn > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_alp_npatch(vals: *const f64, keys: *const i64, nn: c_int) -> u32 {
    if nn <= 0 || vals.is_null() || keys.is_null() {
        return 0;
    }
    let n = nn as usize;
    // SAFETY: caller guarantees `vals` and `keys` hold `n` readable elements.
    let vs = unsafe { slice::from_raw_parts(vals, n) };
    // SAFETY: caller guarantees `keys` holds `n` readable elements.
    let ks = unsafe { slice::from_raw_parts(keys, n) };
    let mut count = 0u32;
    for (&v, &k) in vs.iter().zip(ks.iter()) {
        if alp_patched(v, k) {
            count += 1;
        }
    }
    count
}

/// Estimates encoded ALP chunk bytes from a sample (`sift_f8_est_alp`).
///
/// # Safety
/// `samp` must hold `sn` readable f64s when `sn > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f8_est_alp(samp: *const f64, sn: u32, nn: u32, is_f4: bool) -> u64 {
    if sn == 0 || samp.is_null() {
        return u64::MAX;
    }
    // SAFETY: caller guarantees `samp` holds `sn` readable f64s.
    let s = unsafe { slice::from_raw_parts(samp, sn as usize) };
    est_alp(s, nn, is_f4)
}

/// Builds the `[u32 blob_len, u32 npatch, blob, pad8, patch_pos..., pad8, patch_bits...]`
/// body for `sift_alp_put`.
///
/// # Safety
/// `blob` holds `blob_len` bytes; `vals` and `keys` hold `nn` entries; `out_*` are writable.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_alp_put_bytes(
    blob: *const u8,
    blob_len: usize,
    vals: *const f64,
    keys: *const i64,
    nn: c_int,
    npatch: u32,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
    out_cap: *mut usize,
) {
    let mut out = Vec::with_capacity(8 + blob_len + 8 + (npatch as usize) * 12);
    out.extend_from_slice(&(blob_len as u32).to_le_bytes());
    out.extend_from_slice(&npatch.to_le_bytes());
    if blob_len > 0 && !blob.is_null() {
        // SAFETY: caller guarantees `blob` holds `blob_len` readable bytes.
        out.extend_from_slice(unsafe { slice::from_raw_parts(blob, blob_len) });
    }
    while (out.len() & 7) != 0 {
        out.push(0);
    }
    if npatch > 0 && nn > 0 && !vals.is_null() && !keys.is_null() {
        let n = nn as usize;
        // SAFETY: caller guarantees `vals` and `keys` hold `n` readable elements.
        let vs = unsafe { slice::from_raw_parts(vals, n) };
        // SAFETY: caller guarantees `keys` holds `n` readable elements.
        let ks = unsafe { slice::from_raw_parts(keys, n) };
        for i in 0..n {
            if alp_patched(vs[i], ks[i]) {
                out.extend_from_slice(&(i as u32).to_le_bytes());
            }
        }
        while (out.len() & 7) != 0 {
            out.push(0);
        }
        for i in 0..n {
            if alp_patched(vs[i], ks[i]) {
                out.extend_from_slice(&vs[i].to_le_bytes());
            }
        }
    }
    // SAFETY: caller guarantees `out_*` are writable.
    unsafe { export_vec_buf(out, out_ptr, out_len, out_cap) };
}

/// Decodes contiguous range `[k0, k0 + n)` of an ALP chunk (`sift_alp_f8`).
///
/// # Safety
/// `body` holds `body_len` readable bytes; `out` holds `n` writable f64s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_alp_f8(
    body: *const u8,
    body_len: u32,
    nnonnull: u32,
    k0: u32,
    n: u32,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees `body` holds `body_len` bytes and `out` holds `n` writable f64s.
        unsafe {
            with_alp_decode(body, body_len, nnonnull, n, out, |alp, dst| {
                if n == nnonnull && k0 == 0 {
                    alp.decode_all(dst)
                } else {
                    alp.decode_range(k0, dst)
                }
            })
        }
    })
}

unsafe fn with_alp_decode(
    body: *const u8,
    body_len: u32,
    nnonnull: u32,
    count: u32,
    out: *mut f64,
    decode: impl FnOnce(&AlpChunk<'_>, &mut [f64]) -> Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    if body.is_null() {
        return Err(corrupt_data("null ALP chunk body"));
    }
    // SAFETY: caller guarantees `body` holds `body_len` readable bytes.
    let raw = unsafe { slice::from_raw_parts(body, body_len as usize) };
    let alp = AlpChunk::open(raw, nnonnull, false, &CAbiHost)?;
    if count == 0 {
        return Ok(());
    }
    // SAFETY: caller guarantees `out` holds `count` writable f64s.
    let dst = unsafe { slice::from_raw_parts_mut(out, count as usize) };
    decode(&alp, dst)
}

/// Decodes selected rows `idx[0..m)` of an ALP chunk (`sift_alp_f8_sel`).
///
/// # Safety
/// `body` holds `body_len` bytes; `idx` and `out` hold `m` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_alp_f8_sel(
    body: *const u8,
    body_len: u32,
    nnonnull: u32,
    idx: *const u32,
    m: u32,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees `body`, `idx`, and `out` satisfy their lengths.
        unsafe {
            with_alp_decode(body, body_len, nnonnull, m, out, |alp, dst| {
                let idxs = slice::from_raw_parts(idx, m as usize);
                alp.decode_sel(idxs, dst)
            })
        }
    })
}

/// Validates and opens an ALP-RD chunk header into `CSiftAlpRd` (`sift_alp_rd_open`).
///
/// # Safety
/// `body` holds `body_len` readable bytes; `rd` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_alp_rd_open(
    body: *const u8,
    body_len: u32,
    nnonnull: u32,
    rd: *mut CSiftAlpRd,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if body.is_null() || rd.is_null() {
            return Err(corrupt_data("null ALP-RD chunk body or output"));
        }
        // SAFETY: caller guarantees `body` holds `body_len` readable bytes.
        let raw = unsafe { slice::from_raw_parts(body, body_len as usize) };
        let _opened = AlpRd::open(raw, nnonnull)?;
        let head = 24usize;
        let lb = raw[0];
        let nd = raw[1];
        let tz = raw[2];
        let rb = 64u8 - lb - tz;
        let n_exc = u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]);
        let clen = (((u64::from(nnonnull) * 3).div_ceil(8)) + 7) & !7;
        let rlen = (((u64::from(nnonnull) * u64::from(rb)).div_ceil(8)) + 7) & !7;
        let mut dict = [0u16; 8];
        for (i, slot) in dict.iter_mut().enumerate() {
            let off = 8 + i * 2;
            *slot = u16::from_le_bytes([raw[off], raw[off + 1]]);
        }
        // SAFETY: `AlpRd::open` validated `head + clen + rlen + elen <= body_len`.
        let codes = unsafe { body.add(head) };
        // SAFETY: validated offset inside `body`.
        let rights = unsafe { codes.add(clen as usize) };
        // SAFETY: validated offset inside `body`.
        let exc = unsafe { rights.add(rlen as usize) };
        // SAFETY: caller guarantees `rd` is writable.
        unsafe {
            ptr::write(
                rd,
                CSiftAlpRd {
                    codes,
                    rights,
                    exc,
                    clen,
                    rlen,
                    nn: nnonnull,
                    n_exc,
                    nd: c_int::from(nd),
                    rb: c_int::from(rb),
                    tz: c_int::from(tz),
                    dict,
                },
            );
        }
        Ok(())
    })
}

unsafe fn alprd_reconstruct<'a>(rd: &'a CSiftAlpRd) -> Result<AlpRd<'a>, SiftError> {
    if rd.codes.is_null() {
        return Err(corrupt_data("null ALP-RD codes pointer"));
    }
    let head = 24usize;
    let elen = ((u64::from(rd.n_exc) * 4) + 7) & !7;
    let total = (head as u64)
        .checked_add(rd.clen)
        .and_then(|v| v.checked_add(rd.rlen))
        .and_then(|v| v.checked_add(elen))
        .ok_or_else(|| corrupt_data("ALP-RD length overflow"))? as usize;
    // SAFETY: `rd.codes` was computed as `body + 24` in `sift_rs_alp_rd_open`.
    let body = unsafe { slice::from_raw_parts(rd.codes.sub(head), total) };
    AlpRd::open(body, rd.nn)
}

use sift_host::SiftError;

/// Decodes contiguous range `[k0, k1)` of an opened `CSiftAlpRd` (`sift_alp_rd_f8`).
///
/// # Safety
/// `rd` was initialized by `sift_rs_alp_rd_open`; `out` holds `k1 - k0` writable f64s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_alp_rd_f8(
    rd: *const CSiftAlpRd,
    k0: c_int,
    k1: c_int,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if k1 <= k0 {
            return Ok(());
        }
        if rd.is_null() {
            return Err(corrupt_data("null ALP-RD handle"));
        }
        // SAFETY: caller passes an initialized `CSiftAlpRd`.
        let opened = unsafe { alprd_reconstruct(&*rd)? };
        let count = (k1 - k0) as usize;
        // SAFETY: caller guarantees `out` holds `count` writable f64s.
        let dst = unsafe { slice::from_raw_parts_mut(out, count) };
        opened.decode_range(k0 as u32, dst)
    })
}

/// Decodes selected rows `idx[0..m)` of an opened `CSiftAlpRd` (`sift_alp_rd_f8_sel`).
///
/// # Safety
/// `rd` was initialized by `sift_rs_alp_rd_open`; `idx` and `out` hold `m` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_alp_rd_f8_sel(
    rd: *const CSiftAlpRd,
    idx: *const u32,
    m: c_int,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if m <= 0 {
            return Ok(());
        }
        if rd.is_null() {
            return Err(corrupt_data("null ALP-RD handle"));
        }
        // SAFETY: caller passes an initialized `CSiftAlpRd`.
        let opened = unsafe { alprd_reconstruct(&*rd)? };
        // SAFETY: caller guarantees `idx` and `out` hold `m` entries.
        let idxs = unsafe { slice::from_raw_parts(idx, m as usize) };
        // SAFETY: caller guarantees `out` holds `m` writable f64s.
        let dst = unsafe { slice::from_raw_parts_mut(out, m as usize) };
        opened.decode_sel(idxs, dst)
    })
}
