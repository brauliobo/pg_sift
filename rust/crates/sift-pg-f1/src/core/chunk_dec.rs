//! C-ABI FFI exports for Format 1 chunk decoding (`sift_cchunk_decode*`).

use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_codec::{CcChunk, f8_from_key};

use crate::c_host::CAbiHost;
use crate::core::chunk::{
    corrupt_data, decode_chunk_i64_inner, decode_for_sel_i64, decode_strs_inner, unpack_lsb_at,
};
use crate::core::{
    SIFT_COLENC_CC, SIFT_COLENC_CONST, SIFT_COLENC_FOR, SIFT_COLENC_ISTR, SIFT_COLENC_STRS,
    SiftCChunkC, bit_test,
};
/// Rust backend for `sift_cchunk_decode` (zero `longjmp` through Rust frames).
///
/// # Safety
/// `c` must be valid; `dst` must hold `c.n` writable `i64` elements; `err` must be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cchunk_decode(
    c: *const SiftCChunkC,
    dst: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            if c.is_null() || dst.is_null() {
                return Ok(());
            }
            // SAFETY: caller guarantees valid `c`.
            let cr = unsafe { &*c };
            // SAFETY: caller guarantees `dst` has `cr.n` writable i64s.
            let out = unsafe { slice::from_raw_parts_mut(dst, cr.n as usize) };
            decode_chunk_i64_inner(cr, out)
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

/// Rust backend for `sift_cchunk_decode_u32` (zero `longjmp` through Rust frames).
///
/// # Safety
/// `c` must be valid; `dst` must hold `c.n` writable `u32` elements; `err` must be null or writable.
pub unsafe fn sift_rs_cchunk_decode_u32(
    c: *const SiftCChunkC,
    dst: *mut u32,
) -> Result<(), sift_host::SiftError> {
    if c.is_null() || dst.is_null() {
        return Ok(());
    }
    // SAFETY: caller guarantees valid `c`.
    let cr = unsafe { &*c };
    let n = cr.n as usize;
    // SAFETY: caller guarantees `dst` has `n` writable u32s.
    let out = unsafe { slice::from_raw_parts_mut(dst, n) };
    if cr.enc == SIFT_COLENC_CC {
        // SAFETY: `cr.payload` holds `cr.paylen` readable bytes.
        let pl = unsafe { slice::from_raw_parts(cr.payload, cr.paylen as usize) };
        let cc = CcChunk::open_rows(pl, false, cr.n, &CAbiHost)?;
        cc.decode_u32(out)?;
    } else {
        let mut tmp = vec![0i64; n];
        decode_chunk_i64_inner(cr, &mut tmp)?;
        for (d, s) in out.iter_mut().zip(tmp.iter()) {
            *d = *s as u32;
        }
    }
    // SAFETY: `cr.nulls` is null or covers `cr.n` lanes of `out`.
    unsafe { super::zero_null_lanes(cr.nulls, cr.n, out, 0u32) };
    Ok(())
}

/// Rust backend for `sift_cchunk_decode_codes` (zero `longjmp` through Rust frames).
///
/// # Safety
/// `c` must be valid; `dst` must hold `c.n` writable `u32` elements; `err` must be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cchunk_decode_codes(
    c: *const SiftCChunkC,
    ndict: u32,
    dst: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller contract to `sift_rs_cchunk_decode_u32`.
    crate::try_status!(unsafe {
        sift_pg_base::guard::run_ffi(err, || sift_rs_cchunk_decode_u32(c, dst))
    });
    {
        let _f = || {
            if c.is_null() || dst.is_null() {
                return Ok(());
            }
            // SAFETY: `c` is valid and `dst` holds `cr.n` decoded u32s.
            let n = unsafe { (*c).n } as usize;
            // SAFETY: `dst` holds `n` readable u32s.
            let out = unsafe { slice::from_raw_parts(dst, n) };
            let limit = ndict.saturating_add(1);
            for &code in out {
                if code >= limit {
                    return Err(corrupt_data(format!(
                        "invalid column chunk: a code is past the table it indexes ({limit} entries)"
                    )));
                }
            }
            Ok(())
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

/// Rust backend for `sift_cchunk_decode_f8` (zero `longjmp` through Rust frames).
///
/// # Safety
/// `c` must be valid; `dst` must hold `c.n` writable `f64` elements; `err` must be null or writable.
pub unsafe fn sift_rs_cchunk_decode_f8(
    c: *const SiftCChunkC,
    dst: *mut f64,
) -> Result<(), sift_host::SiftError> {
    if c.is_null() || dst.is_null() {
        return Ok(());
    }
    // SAFETY: caller guarantees valid `c`.
    let cr = unsafe { &*c };
    let n = cr.n as usize;
    // SAFETY: caller guarantees `dst` has `n` writable f64s.
    let out = unsafe { slice::from_raw_parts_mut(dst, n) };
    if cr.enc == SIFT_COLENC_CC {
        // SAFETY: `cr.payload` holds `cr.paylen` readable bytes.
        let pl = unsafe { slice::from_raw_parts(cr.payload, cr.paylen as usize) };
        CcChunk::open_rows(pl, false, cr.n, &CAbiHost)?.decode_f8(out)?;
        // SAFETY: `cr.nulls` is null or covers `cr.n` lanes of `out`.
        unsafe { super::zero_null_lanes(cr.nulls, cr.n, out, 0.0) };
    } else {
        let mut tmp = vec![0i64; n];
        decode_chunk_i64_inner(cr, &mut tmp)?;
        for i in 0..n {
            out[i] = f8_from_key(tmp[i]);
        }
    }
    Ok(())
}

/// Rust backend for `sift_cchunk_decode_sel` (zero `longjmp` through Rust frames).
///
/// # Safety
/// `c` must be valid; `idx` and `dst` must hold `m` elements; `err` must be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cchunk_decode_sel(
    c: *const SiftCChunkC,
    idx: *const u32,
    m: u32,
    dst: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            if c.is_null() || m == 0 || idx.is_null() || dst.is_null() {
                return Ok(());
            }
            // SAFETY: caller guarantees valid `c`, `idx[0..m]`, `dst[0..m]`.
            // SAFETY: `idx` holds `m` readable u32s.
            // SAFETY: `dst` holds `m` writable i64s.
            let (cr, islice, out) = unsafe {
                (
                    &*c,
                    slice::from_raw_parts(idx, m as usize),
                    slice::from_raw_parts_mut(dst, m as usize),
                )
            };
            match cr.enc {
                SIFT_COLENC_STRS | SIFT_COLENC_ISTR => {
                    let (off, _) = decode_strs_inner(cr)?;
                    for (k, &pos) in islice.iter().enumerate() {
                        let p = pos as usize;
                        out[k] = i64::from(off[p + 1] - off[p]);
                    }
                }
                SIFT_COLENC_CC => {
                    // SAFETY: `cr.payload` holds `cr.paylen` readable bytes.
                    let pl = unsafe { slice::from_raw_parts(cr.payload, cr.paylen as usize) };
                    let cc = CcChunk::open_rows(pl, false, cr.n, &CAbiHost)?;
                    cc.decode_sel(islice, out)?;
                }
                SIFT_COLENC_CONST => {
                    out.fill(cr.base);
                }
                SIFT_COLENC_FOR => {
                    // SAFETY: `cr.payload` holds `cr.paylen` readable bytes.
                    let pl = unsafe { slice::from_raw_parts(cr.payload, cr.paylen as usize) };
                    decode_for_sel_i64(pl, cr.bits, cr.base, islice, out);
                }
                _ => {
                    // SAFETY: `cr.payload` holds `cr.paylen` readable bytes.
                    let pl = unsafe { slice::from_raw_parts(cr.payload, cr.paylen as usize) };
                    let bits = u32::from(cr.bits);
                    for (k, &pos) in islice.iter().enumerate() {
                        let u = unpack_lsb_at(pl, bits, pos as usize);
                        out[k] = cr.base.wrapping_add(i64::from(u));
                    }
                }
            }
            if !cr.nulls.is_null() {
                for (k, &pos) in islice.iter().enumerate() {
                    // SAFETY: `cr.nulls` covers `cr.n` bits.
                    if unsafe { bit_test(cr.nulls, pos) } {
                        out[k] = 0;
                    }
                }
            }
            Ok(())
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}
