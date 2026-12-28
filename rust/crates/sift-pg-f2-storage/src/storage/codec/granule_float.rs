use crate::c::CAbiHost;
use crate::f2::storage::codec::core::export_vec_buf;
use crate::f2::storage::common::corrupt_data;
use core::ffi::c_int;
use core::{ptr, slice};
use sift_codec::{AlpChunk, AlpRd, f8_from_key};
/// C-ABI mirror of `SiftAlpRd` in `src/col/granule/filter.h`.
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
pub unsafe fn sift_alp_npatch(vals: *const f64, keys: *const i64, nn: c_int) -> u32 {
    if nn <= 0 || vals.is_null() || keys.is_null() {
        return 0;
    }
    let n = nn as usize;
    let (vs, ks) = unsafe {
        (
            slice::from_raw_parts(vals, n),
            slice::from_raw_parts(keys, n),
        )
    };
    let mut count = 0u32;
    for (&v, &k) in vs.iter().zip(ks.iter()) {
        if alp_patched(v, k) {
            count += 1;
        }
    }
    count
}
pub(crate) struct SiftRsAlpPutBytesArgs<'a0, 'a1, 'a2> {
    pub(crate) blob: *const u8,
    pub(crate) blob_len: usize,
    pub(crate) vals: *const f64,
    pub(crate) keys: *const i64,
    pub(crate) nn: c_int,
    pub(crate) npatch: u32,
    pub(crate) out_ptr: &'a0 mut *mut u8,
    pub(crate) out_len: &'a1 mut usize,
    pub(crate) out_cap: &'a2 mut usize,
}
pub(crate) unsafe fn sift_rs_alp_put_bytes(
    SiftRsAlpPutBytesArgs {
        blob,
        blob_len,
        vals,
        keys,
        nn,
        npatch,
        out_ptr,
        out_len,
        out_cap,
    }: SiftRsAlpPutBytesArgs<'_, '_, '_>,
) {
    unsafe {
        let mut out = Vec::with_capacity(8 + blob_len + 8 + (npatch as usize) * 12);
        out.extend_from_slice(&(blob_len as u32).to_le_bytes());
        out.extend_from_slice(&npatch.to_le_bytes());
        if blob_len > 0 && !blob.is_null() {
            out.extend_from_slice(slice::from_raw_parts(blob, blob_len));
        }
        while (out.len() & 7) != 0 {
            out.push(0);
        }
        if npatch > 0 && nn > 0 && !vals.is_null() && !keys.is_null() {
            let n = nn as usize;
            let (vs, ks) = (
                slice::from_raw_parts(vals, n),
                slice::from_raw_parts(keys, n),
            );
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
        export_vec_buf(out, out_ptr, out_len, out_cap);
    }
}
pub(crate) unsafe fn sift_rs_alp_f8(
    body: *const u8,
    body_len: u32,
    nnonnull: u32,
    k0: u32,
    n: u32,
    out: *mut f64,
) -> Result<(), SiftError> {
    unsafe {
        with_alp_decode(body, body_len, nnonnull, n, out, |alp, dst| {
            if n == nnonnull && k0 == 0 {
                alp.decode_all(dst)
            } else {
                alp.decode_range(k0, dst)
            }
        })
    }
}
unsafe fn with_alp_decode(
    body: *const u8,
    body_len: u32,
    nnonnull: u32,
    count: u32,
    out: *mut f64,
    decode: impl FnOnce(&AlpChunk<'_>, &mut [f64]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    unsafe {
        if body.is_null() {
            return Err(corrupt_data("null ALP chunk body"));
        }
        let raw = slice::from_raw_parts(body, body_len as usize);
        let alp = AlpChunk::open(raw, nnonnull, false, &CAbiHost)?;
        if count == 0 {
            return Ok(());
        }
        let dst = slice::from_raw_parts_mut(out, count as usize);
        decode(&alp, dst)
    }
}
pub(crate) unsafe fn sift_rs_alp_f8_sel(
    body: *const u8,
    body_len: u32,
    nnonnull: u32,
    idx: *const u32,
    m: u32,
    out: *mut f64,
) -> Result<(), SiftError> {
    unsafe {
        with_alp_decode(body, body_len, nnonnull, m, out, |alp, dst| {
            let idxs = slice::from_raw_parts(idx, m as usize);
            alp.decode_sel(idxs, dst)
        })
    }
}
pub(crate) unsafe fn sift_rs_alp_rd_open(
    body: *const u8,
    body_len: u32,
    nnonnull: u32,
    rd: *mut CSiftAlpRd,
) -> Result<(), SiftError> {
    unsafe {
        if body.is_null() || rd.is_null() {
            return Err(corrupt_data("null ALP-RD chunk body or output"));
        }
        let raw = slice::from_raw_parts(body, body_len as usize);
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
        let codes = body.add(head);
        let rights = codes.add(clen as usize);
        let exc = rights.add(rlen as usize);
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
        Ok(())
    }
}
fn alprd_reconstruct<'a>(rd: &'a CSiftAlpRd) -> Result<AlpRd<'a>, SiftError> {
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
    let body = unsafe { slice::from_raw_parts(rd.codes.sub(head), total) };
    AlpRd::open(body, rd.nn)
}
use sift_host::SiftError;
pub(crate) unsafe fn sift_rs_alp_rd_f8(
    rd: *const CSiftAlpRd,
    k0: c_int,
    k1: c_int,
    out: *mut f64,
) -> Result<(), SiftError> {
    unsafe {
        if k1 <= k0 {
            return Ok(());
        }
        if rd.is_null() {
            return Err(corrupt_data("null ALP-RD handle"));
        }
        let opened = alprd_reconstruct(&*rd)?;
        let count = (k1 - k0) as usize;
        let dst = slice::from_raw_parts_mut(out, count);
        opened.decode_range(k0 as u32, dst)
    }
}
