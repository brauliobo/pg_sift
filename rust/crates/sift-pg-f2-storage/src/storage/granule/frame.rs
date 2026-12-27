//! Live C-ABI cutover for `src/col/granule/enc_frame.c`.

use core::ffi::{c_char, c_int, c_void};
use core::{ptr, slice};
use sift_abi::format::{SIFT_CC_ALG_LZ4, SIFT_CC_ALG_ZSTD};
use sift_pg_base::host_result;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2::storage::abi::base::{
    sift_f2d_colz_available, sift_f2d_colz_bound, sift_f2d_colz_compress, sift_f2d_colz_decompress,
};
use crate::f2::storage::abi::granule::{
    CChunk, CStringInfoData, GRANULE_FRAME_ROWS, SIFT_CFILT_ALL_TRUE, SIFT_CFILT_BITS,
    SIFT_CFILT_DENSE_WORDS, SIFT_CFILT_UNSUPPORTED, SIFT_ENC_FRAMED, maxalign64, sift_cc_close,
    sift_f2d_gran_bss_decode_f8, sift_f2d_gran_bss_encode_f8, sift_f2d_gran_cc_blob_ints_try,
    sift_f2d_gran_cc_blob_open_try, sift_f2d_gran_cc_decode_strs_dict_try,
    sift_f2d_gran_cc_decode_strs_into_try, sift_f2d_gran_cc_strs_bytes_try,
    sift_f2d_gran_cfilt_blocks_skipped, sift_f2d_gran_cfilt_framed_begin,
    sift_f2d_gran_cfilt_framed_end, sift_f2d_gran_sb_append, sift_f2d_gran_sb_init,
    sift_f2d_gran_sb_pad8, sift_f2d_gran_sb_spaces, sift_f2d_scope_alloc,
    sift_f2d_scope_alloc_huge, sift_f2d_scope_free,
};
use crate::f2::storage::common::{corrupt_err, err_from_buf, oom_err, unsupported_err};
const FRAME_HDR_BYTES: u32 = 8;

pub type CFramePutFn =
    unsafe extern "C" fn(out: *mut CStringInfoData, start: c_int, cnt: c_int, arg: *mut c_void);

pub type CFrameCcFn = unsafe extern "C" fn(
    cc: *mut c_void,
    cnt: u32,
    live: *const u64,
    live_nn: u32,
    dense: *mut u64,
    arg: *mut c_void,
) -> c_int;

/// # Safety
/// `c` points to a readable `SiftChunk`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_chunk_framed(c: *const CChunk) -> bool {
    if c.is_null() {
        return false;
    }
    // SAFETY: `c` is readable.
    let cr = unsafe { &*c };
    if cr.ref_.is_null() {
        return false;
    }
    // SAFETY: `cr.ref_` is non-null.
    (unsafe { (*cr.ref_).enc } & SIFT_ENC_FRAMED) != 0
}

fn frame_at(c: &CChunk, f: u32) -> Result<(*const u8, u32, c_int), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if c.body_len < FRAME_HDR_BYTES {
            return Err(corrupt_err(
                "sift: a framed chunk is shorter than its header",
            ));
        }
        let body = c.body.cast::<u8>();
        let (nframes, frame_rows) = (
            ptr::read_unaligned(body.cast::<u32>()),
            ptr::read_unaligned(body.add(4).cast::<u32>()),
        );
        let expect_nf = (c.nnonnull as u32).div_ceil(GRANULE_FRAME_ROWS);
        if frame_rows != GRANULE_FRAME_ROWS || nframes != expect_nf || f >= nframes {
            return Err(corrupt_err(format!(
                "sift: a framed chunk of {} values has {nframes} frames of {frame_rows}",
                c.nnonnull
            )));
        }
        let table = FRAME_HDR_BYTES + (maxalign64(u64::from(nframes + 1) * 4) as u32);
        if c.body_len < table {
            return Err(corrupt_err(
                "sift: a framed chunk is shorter than its table of frames",
            ));
        }
        let (lo, hi) = {
            let base = body.add((FRAME_HDR_BYTES + f * 4) as usize);
            (
                ptr::read_unaligned(base.cast::<u32>()),
                ptr::read_unaligned(base.add(4).cast::<u32>()),
            )
        };
        if lo > hi || hi > c.body_len - table {
            return Err(corrupt_err(
                "sift: a frame of a framed chunk is past its end",
            ));
        }
        let cnt =
            (GRANULE_FRAME_ROWS as c_int).min(c.nnonnull - ((f * GRANULE_FRAME_ROWS) as c_int));
        Ok((body.add((table + lo) as usize), hi - lo, cnt))
    }
}

fn frame_str_blob(c: &CChunk, f: u32) -> Result<(*const u8, u32, c_int), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (p, avail, cnt) = frame_at(c, f)?;
        if avail < 8 {
            return Err(corrupt_err(
                "sift: a frame of strings is shorter than its length",
            ));
        }
        let blen = ptr::read_unaligned(p.cast::<u32>());
        if blen > avail - 8 {
            return Err(corrupt_err(format!(
                "sift: a frame of strings of {blen} bytes does not fit its chunk of {avail}"
            )));
        }
        Ok((p.add(8), blen, cnt))
    }
}

/// # Safety
/// Called via granule trampoline for `sift_frames_put`.
pub(crate) unsafe fn sift_rs_frames_put(
    s: *mut CStringInfoData,
    nn: c_int,
    put_fn: CFramePutFn,
    arg: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let nframes = (nn.max(0) as u32).div_ceil(GRANULE_FRAME_ROWS);
        let mut off = vec![0u32; (nframes as usize) + 1];
        let mut frames = CStringInfoData {
            data: ptr::null_mut(),
            len: 0,
            maxlen: 0,
            cursor: 0,
            pad: 0,
        };
        host_result!(sift_f2d_gran_sb_init(&mut frames))?;
        let res = (|| -> Result<(), sift_host::SiftError> {
            for f in 0..nframes {
                let start = (f * GRANULE_FRAME_ROWS) as c_int;
                let cnt = (GRANULE_FRAME_ROWS as c_int).min(nn - start);
                put_fn(&mut frames, start, cnt, arg);
                let mut peb = SiftErrBuf::zeroed();
                let pst = sift_f2d_gran_sb_pad8(&mut frames, &mut peb);
                if pst != SiftStatus::Ok {
                    return Err(err_from_buf(pst, &peb));
                }
                off[(f as usize) + 1] = frames.len as u32;
            }
            let hdr = [nframes, GRANULE_FRAME_ROWS];
            let table = maxalign64(u64::from(nframes + 1) * 4) as usize;
            let raw_tbl = ((nframes as usize) + 1) * 4;
            let mut aeb = SiftErrBuf::zeroed();
            let st1 = sift_f2d_gran_sb_append(s, hdr.as_ptr().cast::<u8>(), 8, &mut aeb);
            if st1 != SiftStatus::Ok {
                return Err(err_from_buf(st1, &aeb));
            }
            let st2 = sift_f2d_gran_sb_append(s, off.as_ptr().cast::<u8>(), raw_tbl, &mut aeb);
            if st2 != SiftStatus::Ok {
                return Err(err_from_buf(st2, &aeb));
            }
            if table > raw_tbl {
                let st3 = sift_f2d_gran_sb_spaces(s, (table - raw_tbl) as c_int, &mut aeb);
                if st3 != SiftStatus::Ok {
                    return Err(err_from_buf(st3, &aeb));
                }
            }
            let st4 =
                sift_f2d_gran_sb_append(s, frames.data.cast::<u8>(), frames.len as usize, &mut aeb);
            if st4 != SiftStatus::Ok {
                return Err(err_from_buf(st4, &aeb));
            }
            Ok(())
        })();
        sift_f2d_scope_free(frames.data.cast::<c_void>());
        res
    }
}

/// # Safety
/// Called via granule trampoline for `sift_frame_strs`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_frame_strs(
    c: *const CChunk,
    f: u32,
    off: *mut *mut u32,
    bytes: *mut *mut c_char,
    cnt_out: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (blob, blen, cnt) = frame_str_blob(&*c, f)?;
        let mut eb = SiftErrBuf::zeroed();
        let st = sift_f2d_gran_cc_decode_strs_dict_try(blob, blen, cnt, off, bytes, &mut eb);
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        *cnt_out = cnt;
        Ok(())
    }
}

/// # Safety
/// Called via granule trampoline for `sift_frames_strs`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_frames_strs(
    c: *const CChunk,
    k0: c_int,
    k1: c_int,
    p: *mut *const c_char,
    len: *mut u32,
    bytes_out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if k1 <= k0 {
            return Ok(());
        }
        let cr = &*c;
        let f0 = (k0 as u32) / GRANULE_FRAME_ROWS;
        let f1 = ((k1 - 1) as u32) / GRANULE_FRAME_ROWS;
        let mut total = 0u64;
        for f in f0..=f1 {
            let (blob, blen, cnt) = frame_str_blob(cr, f)?;
            let b = sift_pg_base::guard::host_out(0u64, |output, eb| {
                sift_f2d_gran_cc_strs_bytes_try(blob, blen, cnt, output, eb)
            })?;
            total += b;
        }
        if total > u64::from(u32::MAX) {
            return Err(corrupt_err(format!(
                "sift: the strings of {} frames are {total} bytes, more than a chunk holds",
                f1 - f0 + 1
            )));
        }
        let mut aeb = SiftErrBuf::zeroed();
        let all = sift_f2d_scope_alloc_huge((total + 1) as usize, &mut aeb).cast::<c_char>();
        if all.is_null() {
            return Err(oom_err());
        }
        let mut at = 0u64;
        let mut off = [0u32; (GRANULE_FRAME_ROWS as usize) + 1];
        for f in f0..=f1 {
            let base = (f * GRANULE_FRAME_ROWS) as c_int;
            let (blob, blen, cnt) = frame_str_blob(cr, f)?;
            let mut deb = SiftErrBuf::zeroed();
            let dst = sift_f2d_gran_cc_decode_strs_into_try(
                blob,
                blen,
                cnt,
                off.as_mut_ptr(),
                all.add(at as usize),
                total - at + 1,
                &mut deb,
            );
            if dst != SiftStatus::Ok {
                return Err(err_from_buf(dst, &deb));
            }
            let lo = (k0 - base).max(0);
            let hi = (k1 - base).min(cnt);
            for k in lo..hi {
                let ku = k as usize;
                let dst_i = (base + k - k0) as usize;

                *p.add(dst_i) = all.add((at as usize) + (off[ku] as usize));
                *len.add(dst_i) = off[ku + 1] - off[ku];
            }
            at += u64::from(off[cnt as usize]);
        }
        if !bytes_out.is_null() {
            *bytes_out = all.cast::<c_void>();
        }
        Ok(())
    }
}

/// # Safety
/// Called via granule trampoline for `sift_frames_strs_sel`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_frames_strs_sel(
    c: *const CChunk,
    idx: *const u32,
    n: c_int,
    p: *mut *const c_char,
    len: *mut u32,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let cnt_n = n.max(0) as usize;
        if cnt_n == 0 {
            return Ok(());
        }
        let islice = slice::from_raw_parts(idx, cnt_n);
        let mut i = 0usize;
        while i < cnt_n {
            let frame = islice[i] / GRANULE_FRAME_ROWS;
            let base = frame * GRANULE_FRAME_ROWS;
            let mut off = ptr::null_mut();
            let mut bytes = ptr::null_mut();
            let mut fcnt: c_int = 0;
            let mut eb = SiftErrBuf::zeroed();
            let st = crate::guard::run_ffi(&mut eb, || {
                sift_rs_frame_strs(c, frame, &mut off, &mut bytes, &mut fcnt)
            });
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            let res = (|| -> Result<(), sift_host::SiftError> {
                while i < cnt_n && islice[i] / GRANULE_FRAME_ROWS == frame {
                    let k = islice[i] - base;
                    if k >= fcnt as u32 {
                        return Err(corrupt_err("sift: a string rank is past its frame"));
                    }

                    let o0 = *off.add(k as usize);
                    let o1 = *off.add((k as usize) + 1);
                    *p.add(i) = bytes.add(o0 as usize);
                    *len.add(i) = o1 - o0;

                    i += 1;
                }
                Ok(())
            })();
            sift_f2d_scope_free(off.cast::<c_void>());
            res?;
        }
        Ok(())
    }
}

/// # Safety
/// Called via granule trampoline for `sift_frames_block_strs`.
pub(crate) unsafe fn sift_rs_frames_block_strs(
    c: *const CChunk,
    offs: *mut *mut u32,
    bytes: *mut *mut c_char,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let nn = (*c).nnonnull as usize;
        let mut p_arr: Vec<*const c_char> = vec![ptr::null(); nn.max(1)];
        let mut l_arr: Vec<u32> = vec![0u32; nn.max(1)];
        let mut aeb = SiftErrBuf::zeroed();
        let o = sift_f2d_scope_alloc((nn + 1) * 4, false, &mut aeb).cast::<u32>();
        if o.is_null() {
            return Err(oom_err());
        }
        let mut all = ptr::null_mut();
        if nn > 0 {
            sift_rs_frames_strs(
                c,
                0,
                nn as c_int,
                p_arr.as_mut_ptr(),
                l_arr.as_mut_ptr(),
                &mut all,
            )?;
        } else {
            let mut zeb = SiftErrBuf::zeroed();
            all = sift_f2d_scope_alloc(1, true, &mut zeb);
            if all.is_null() {
                return Err(oom_err());
            }
        }
        for (k, &ptr_k) in p_arr.iter().enumerate().take(nn) {
            let rel = (ptr_k as usize) - (all as usize);
            *o.add(k) = rel as u32;
        }
        let end_off = if nn > 0 {
            (*o.add(nn - 1)) + l_arr[nn - 1]
        } else {
            0
        };

        *o.add(nn) = end_off;
        *offs = o;
        *bytes = all.cast::<c_char>();

        Ok(())
    }
}

/// # Safety
/// Called via granule trampoline for `sift_frame_f8_put`.
pub(crate) unsafe fn sift_rs_frame_f8_put(
    s: *mut CStringInfoData,
    vals: *const f64,
    cnt: c_int,
    alg: c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            let raw_bytes = (cnt.max(0) as usize) * 8;
            let mut planes = vec![0u8; raw_bytes];
            sift_f2d_gran_bss_encode_f8(vals, cnt as u32, planes.as_mut_ptr());
            let mut hdr = [0u32, raw_bytes as u32, raw_bytes as u32];
            let cap = if alg > 0 {
                sift_f2d_colz_bound(alg, raw_bytes)
            } else {
                0
            };
            let mut buf = if cap > 0 { vec![0u8; cap] } else { Vec::new() };
            let clen = if cap > 0 {
                sift_f2d_colz_compress(alg, 0, planes.as_ptr(), raw_bytes, buf.as_mut_ptr(), cap)
            } else {
                0
            };
            if clen != 0 && clen < raw_bytes {
                hdr[0] = alg as u32;
                hdr[2] = clen as u32;
                host_result!(sift_f2d_gran_sb_append(s, hdr.as_ptr().cast::<u8>(), 12))?;
                host_result!(sift_f2d_gran_sb_append(s, buf.as_ptr(), clen))?;
            } else {
                host_result!(sift_f2d_gran_sb_append(s, hdr.as_ptr().cast::<u8>(), 12))?;
                host_result!(sift_f2d_gran_sb_append(s, planes.as_ptr(), raw_bytes))?;
            }
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}

unsafe fn for_each_frame_slice(
    cr: &CChunk,
    k0: c_int,
    k1: c_int,
    mut f: impl FnMut(*const u8, u32, c_int, c_int, c_int, c_int) -> Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    if k1 <= k0 {
        return Ok(());
    }
    let f0 = (k0 as u32) / GRANULE_FRAME_ROWS;
    let f1 = ((k1 - 1) as u32) / GRANULE_FRAME_ROWS;
    for fr in f0..=f1 {
        let (p, len, cnt) = frame_at(cr, fr)?;
        let base = (fr * GRANULE_FRAME_ROWS) as c_int;
        let lo = (k0 - base).max(0);
        let hi = (k1 - base).min(cnt);
        f(p, len, cnt, base, lo, hi)?;
    }
    Ok(())
}

/// # Safety
/// Caller upholds the pointer contract of `sift_frames_f8`.
pub(crate) unsafe fn sift_rs_frames_f8(
    c: *const CChunk,
    k0: c_int,
    k1: c_int,
    out: *mut f64,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let cr = &*c;

        for_each_frame_slice(cr, k0, k1, |p, len, cnt, base, lo, hi| {
            if len < 12 {
                return Err(corrupt_err(
                    "sift: a frame of doubles is shorter than its header",
                ));
            }
            let (alg, raw_len, comp_len) = (
                ptr::read_unaligned(p.cast::<u32>()),
                ptr::read_unaligned(p.add(4).cast::<u32>()),
                ptr::read_unaligned(p.add(8).cast::<u32>()),
            );
            if raw_len != (cnt as u32) * 8
                || comp_len > len - 12
                || (alg == 0 && comp_len != raw_len)
            {
                return Err(corrupt_err(format!(
                    "sift: a frame of {cnt} doubles claims {raw_len} bytes in {comp_len}"
                )));
            }
            let mut planes = vec![0u8; (raw_len as usize) + 8];
            if alg == 0 {
                ptr::copy_nonoverlapping(p.add(12), planes.as_mut_ptr(), raw_len as usize);
            } else {
                if alg != u32::from(SIFT_CC_ALG_LZ4) && alg != u32::from(SIFT_CC_ALG_ZSTD) {
                    return Err(corrupt_err(format!(
                        "sift: a frame of doubles has unknown compression algorithm {alg}"
                    )));
                }
                if !sift_f2d_colz_available(alg as c_int) {
                    return Err(unsupported_err(
                        format!("sift: double frame uses unavailable compression algorithm {alg}"),
                        "Build pg_sift with support for the compression library that wrote the section.",
                    ));
                }
                if !sift_f2d_colz_decompress(
                    alg as c_int,
                    p.add(12),
                    comp_len as usize,
                    planes.as_mut_ptr(),
                    raw_len as usize,
                ) {
                    return Err(corrupt_err(
                        "sift: a frame of doubles does not inflate to its length",
                    ));
                }
            }
            if hi > lo {
                sift_f2d_gran_bss_decode_f8(
                    planes.as_ptr(),
                    cnt as u32,
                    lo as u32,
                    (hi - lo) as u32,
                    out.add((base + lo - k0) as usize),
                );
            }
            Ok(())
        })
    }
}

/// # Safety
/// Called via granule trampoline for `sift_frames_f8_sel`.
pub(crate) unsafe fn sift_rs_frames_f8_sel(
    c: *const CChunk,
    idx: *const u32,
    m: c_int,
    out: *mut f64,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let cnt_m = m.max(0) as usize;
        if cnt_m == 0 {
            return Ok(());
        }
        let (nn, islice) = ((*c).nnonnull, slice::from_raw_parts(idx, cnt_m));
        let mut fbuf = [0.0f64; GRANULE_FRAME_ROWS as usize];
        let mut i = 0usize;
        while i < cnt_m {
            let frame = islice[i] / GRANULE_FRAME_ROWS;
            let base = (frame * GRANULE_FRAME_ROWS) as c_int;
            let cnt = (GRANULE_FRAME_ROWS as c_int).min(nn - base);
            sift_rs_frames_f8(c, base, base + cnt, fbuf.as_mut_ptr())?;
            while i < cnt_m && islice[i] / GRANULE_FRAME_ROWS == frame {
                let k = islice[i] - (base as u32);
                if k >= cnt as u32 {
                    return Err(corrupt_err("sift: a double rank is past its frame"));
                }
                *out.add(i) = fbuf[k as usize];
                i += 1;
            }
        }
        Ok(())
    }
}

/// # Safety
/// Called via granule trampoline for `sift_frames_ints`.
pub(crate) unsafe fn sift_rs_frames_ints(
    c: *const CChunk,
    k0: c_int,
    k1: c_int,
    out: *mut i64,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let cr = &*c;

        for_each_frame_slice(cr, k0, k1, |p, len, cnt, base, lo, hi| {
            {
                sift_f2d_gran_cc_blob_ints_try(
                    p.cast::<c_char>(),
                    len,
                    cnt,
                    lo,
                    hi,
                    out.add((base + lo - k0) as usize),
                )
            }
        })
    }
}

/// # Safety
/// Called via granule trampoline for `sift_frames_ints_sel`.
pub(crate) unsafe fn sift_rs_frames_ints_sel(
    c: *const CChunk,
    idx: *const u32,
    m: c_int,
    out: *mut i64,
) -> Result<(), sift_host::SiftError> {
    let cnt_m = m.max(0) as usize;
    if cnt_m == 0 {
        return Ok(());
    }
    // SAFETY: `c` and `idx` are valid.
    let (cr, islice) = unsafe { (&*c, slice::from_raw_parts(idx, cnt_m)) };
    let mut fbuf = [0i64; GRANULE_FRAME_ROWS as usize];
    let mut i = 0usize;
    while i < cnt_m {
        let frame = islice[i] / GRANULE_FRAME_ROWS;
        let base = frame * GRANULE_FRAME_ROWS;
        let (p, len, cnt) = frame_at(cr, frame)?;
        // SAFETY: decodes frame `frame` integers into `fbuf`.
        unsafe {
            sift_f2d_gran_cc_blob_ints_try(p.cast::<c_char>(), len, cnt, 0, cnt, fbuf.as_mut_ptr())
        }?;
        while i < cnt_m && islice[i] / GRANULE_FRAME_ROWS == frame {
            let k = islice[i] - base;
            if k >= cnt as u32 {
                return Err(corrupt_err("sift: an integer rank is past its frame"));
            }
            // SAFETY: `i < cnt_m`.
            unsafe { *out.add(i) = fbuf[k as usize] };
            i += 1;
        }
    }
    Ok(())
}

/// # Safety
/// Called via granule trampoline for `sift_frames_int_filter`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_frames_int_filter(
    c: *const CChunk,
    live: *const u64,
    dense: *mut u64,
    fn_cb: CFrameCcFn,
    arg: *mut c_void,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let cr = &*c;
        let nn = cr.nnonnull as u32;
        let nframes = nn.div_ceil(GRANULE_FRAME_ROWS);
        let total_words = nn.div_ceil(64) as usize;
        ptr::write_bytes(dense, 0, total_words);
        let mut fdense = [0u64; SIFT_CFILT_DENSE_WORDS];
        let mut ok = true;
        sift_f2d_gran_cfilt_framed_begin();
        let res = (|| -> Result<(), sift_host::SiftError> {
            for f in 0..nframes {
                let base = f * GRANULE_FRAME_ROWS;
                let w0 = (base >> 6) as usize;
                let (p, len, cnt) = frame_at(cr, f)?;
                let cntu = cnt as u32;
                let fw = cntu.div_ceil(64) as usize;
                let flive_nn = if !live.is_null() {
                    let mut acc = 0u32;
                    for w in 0..fw {
                        acc += (*live.add(w0 + w)).count_ones();
                    }
                    if acc == 0 {
                        sift_f2d_gran_cfilt_blocks_skipped();
                        continue;
                    }
                    acc
                } else {
                    cntu
                };
                let cc = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                    sift_f2d_gran_cc_blob_open_try(p.cast::<c_char>(), len, cntu, output, eb)
                })?;
                let live_ptr = if live.is_null() {
                    ptr::null()
                } else {
                    live.add(w0)
                };
                let fres = fn_cb(cc, cntu, live_ptr, flive_nn, fdense.as_mut_ptr(), arg);
                sift_cc_close(cc);
                if fres == SIFT_CFILT_UNSUPPORTED {
                    ok = false;
                    break;
                }
                if fres == SIFT_CFILT_ALL_TRUE {
                    for w in 0..fw {
                        *dense.add(w0 + w) = if live.is_null() {
                            !0u64
                        } else {
                            *live.add(w0 + w)
                        };
                    }
                    if (cntu & 63) != 0 {
                        *dense.add(w0 + fw - 1) &= (1u64 << (cntu & 63)) - 1;
                    }
                } else if fres == SIFT_CFILT_BITS {
                    ptr::copy_nonoverlapping(fdense.as_ptr(), dense.add(w0), fw);
                }
            }
            Ok(())
        })();
        sift_f2d_gran_cfilt_framed_end();
        res?;
        *ok_out = ok;
        Ok(())
    }
}
