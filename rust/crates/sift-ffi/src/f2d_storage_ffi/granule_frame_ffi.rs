//! Live C-ABI cutover for `src/col/granule/enc_frame.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::format::{SIFT_CC_ALG_LZ4, SIFT_CC_ALG_ZSTD};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2d_storage_ffi::abi::{
    sift_f2d_colz_available, sift_f2d_colz_bound, sift_f2d_colz_compress, sift_f2d_colz_decompress,
};
use crate::f2d_storage_ffi::granule_abi::{
    CChunk, CStringInfoData, SIFT_CFILT_ALL_TRUE, SIFT_CFILT_BITS, SIFT_CFILT_DENSE_WORDS,
    SIFT_CFILT_UNSUPPORTED, SIFT_ENC_FRAMED, SIFT_FRAME_ROWS, maxalign64, sift_cc_close,
    sift_f2d_gran_bss_decode_f8, sift_f2d_gran_bss_encode_f8, sift_f2d_gran_cc_blob_ints_try,
    sift_f2d_gran_cc_blob_open_try, sift_f2d_gran_cc_decode_strs_dict_try,
    sift_f2d_gran_cc_decode_strs_into_try, sift_f2d_gran_cc_strs_bytes_try,
    sift_f2d_gran_cfilt_blocks_skipped, sift_f2d_gran_cfilt_framed_begin,
    sift_f2d_gran_cfilt_framed_end, sift_f2d_gran_sb_append, sift_f2d_gran_sb_init,
    sift_f2d_gran_sb_pad8, sift_f2d_gran_sb_spaces, sift_f2d_scope_alloc,
    sift_f2d_scope_alloc_huge, sift_f2d_scope_free,
};
use crate::f2d_storage_ffi::{corrupt_err, err_from_buf, oom_err, unsupported_err};
use crate::ffi_guard;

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

unsafe fn frame_at(c: &CChunk, f: u32) -> Result<(*const u8, u32, c_int), sift_host::SiftError> {
    if c.body_len < FRAME_HDR_BYTES {
        return Err(corrupt_err(
            "sift: a framed chunk is shorter than its header",
        ));
    }
    let body = c.body.cast::<u8>();
    // SAFETY: `c.body_len >= 8`.
    let (nframes, frame_rows) = unsafe {
        (
            ptr::read_unaligned(body.cast::<u32>()),
            ptr::read_unaligned(body.add(4).cast::<u32>()),
        )
    };
    let expect_nf = (c.nnonnull as u32).div_ceil(SIFT_FRAME_ROWS);
    if frame_rows != SIFT_FRAME_ROWS || nframes != expect_nf || f >= nframes {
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
    // SAFETY: `f < nframes` and `table <= c.body_len`.
    let (lo, hi) = unsafe {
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
    let cnt = (SIFT_FRAME_ROWS as c_int).min(c.nnonnull - ((f * SIFT_FRAME_ROWS) as c_int));
    // SAFETY: `table + hi <= c.body_len`.
    Ok((unsafe { body.add((table + lo) as usize) }, hi - lo, cnt))
}

unsafe fn frame_str_blob(
    c: &CChunk,
    f: u32,
) -> Result<(*const u8, u32, c_int), sift_host::SiftError> {
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let (p, avail, cnt) = unsafe { frame_at(c, f)? };
    if avail < 8 {
        return Err(corrupt_err(
            "sift: a frame of strings is shorter than its length",
        ));
    }
    // SAFETY: `avail >= 8`.
    let blen = unsafe { ptr::read_unaligned(p.cast::<u32>()) };
    if blen > avail - 8 {
        return Err(corrupt_err(format!(
            "sift: a frame of strings of {blen} bytes does not fit its chunk of {avail}"
        )));
    }
    // SAFETY: `8 + blen <= avail`.
    Ok((unsafe { p.add(8) }, blen, cnt))
}

/// # Safety
/// Called via granule trampoline for `sift_frames_put`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_frames_put(
    s: *mut CStringInfoData,
    nn: c_int,
    put_fn: CFramePutFn,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nframes = (nn.max(0) as u32).div_ceil(SIFT_FRAME_ROWS);
        let mut off = vec![0u32; (nframes as usize) + 1];
        let mut frames = CStringInfoData {
            data: ptr::null_mut(),
            len: 0,
            maxlen: 0,
            cursor: 0,
            pad: 0,
        };
        crate::guard::host_try(|eb| {
            // SAFETY: initializes temporary `StringInfoData`.
            unsafe { sift_f2d_gran_sb_init(&mut frames, eb) }
        })?;
        let res = (|| -> Result<(), sift_host::SiftError> {
            for f in 0..nframes {
                let start = (f * SIFT_FRAME_ROWS) as c_int;
                let cnt = (SIFT_FRAME_ROWS as c_int).min(nn - start);
                // SAFETY: invokes caller frame encoder callback.
                unsafe { put_fn(&mut frames, start, cnt, arg) };
                let mut peb = SiftErrBuf::zeroed();
                // SAFETY: pads frame payload to 8-byte alignment.
                let pst = unsafe { sift_f2d_gran_sb_pad8(&mut frames, &mut peb) };
                if pst != SiftStatus::Ok {
                    return Err(err_from_buf(pst, &peb));
                }
                off[(f as usize) + 1] = frames.len as u32;
            }
            let hdr = [nframes, SIFT_FRAME_ROWS];
            let table = maxalign64(u64::from(nframes + 1) * 4) as usize;
            let raw_tbl = ((nframes as usize) + 1) * 4;
            let mut aeb = SiftErrBuf::zeroed();
            // SAFETY: appends header, offset table, padding, and frames to `s`.
            let st1 = unsafe { sift_f2d_gran_sb_append(s, hdr.as_ptr().cast::<u8>(), 8, &mut aeb) };
            if st1 != SiftStatus::Ok {
                return Err(err_from_buf(st1, &aeb));
            }
            let st2 =
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                unsafe { sift_f2d_gran_sb_append(s, off.as_ptr().cast::<u8>(), raw_tbl, &mut aeb) };
            if st2 != SiftStatus::Ok {
                return Err(err_from_buf(st2, &aeb));
            }
            if table > raw_tbl {
                let st3 =
                    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                    unsafe { sift_f2d_gran_sb_spaces(s, (table - raw_tbl) as c_int, &mut aeb) };
                if st3 != SiftStatus::Ok {
                    return Err(err_from_buf(st3, &aeb));
                }
            }
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            let st4 = unsafe {
                sift_f2d_gran_sb_append(s, frames.data.cast::<u8>(), frames.len as usize, &mut aeb)
            };
            if st4 != SiftStatus::Ok {
                return Err(err_from_buf(st4, &aeb));
            }
            Ok(())
        })();
        // SAFETY: frees temporary frame buffer.
        unsafe { sift_f2d_scope_free(frames.data.cast::<c_void>()) };
        res
    })
}

/// # Safety
/// Called via granule trampoline for `sift_frame_strs`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_frame_strs(
    c: *const CChunk,
    f: u32,
    off: *mut *mut u32,
    bytes: *mut *mut c_char,
    cnt_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `c` is valid.
        let (blob, blen, cnt) = unsafe { frame_str_blob(&*c, f)? };
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: decodes string block for frame `f`.
        let st =
            unsafe { sift_f2d_gran_cc_decode_strs_dict_try(blob, blen, cnt, off, bytes, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        // SAFETY: `cnt_out` is writable.
        unsafe { *cnt_out = cnt };
        Ok(())
    })
}

/// # Safety
/// Called via granule trampoline for `sift_frames_strs`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_frames_strs(
    c: *const CChunk,
    k0: c_int,
    k1: c_int,
    p: *mut *const c_char,
    len: *mut u32,
    bytes_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if k1 <= k0 {
            return Ok(());
        }
        // SAFETY: `c` is valid.
        let cr = unsafe { &*c };
        let f0 = (k0 as u32) / SIFT_FRAME_ROWS;
        let f1 = ((k1 - 1) as u32) / SIFT_FRAME_ROWS;
        let mut total = 0u64;
        for f in f0..=f1 {
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            let (blob, blen, cnt) = unsafe { frame_str_blob(cr, f)? };
            let mut b = 0u64;
            crate::guard::host_try(|eb| {
                // SAFETY: queries decoded byte length of frame `f`.
                unsafe { sift_f2d_gran_cc_strs_bytes_try(blob, blen, cnt, &mut b, eb) }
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
        // SAFETY: allocates decoded string slab in current scope.
        let all =
            unsafe { sift_f2d_scope_alloc_huge((total + 1) as usize, &mut aeb) }.cast::<c_char>();
        if all.is_null() {
            return Err(oom_err());
        }
        let mut at = 0u64;
        let mut off = [0u32; (SIFT_FRAME_ROWS as usize) + 1];
        for f in f0..=f1 {
            let base = (f * SIFT_FRAME_ROWS) as c_int;
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            let (blob, blen, cnt) = unsafe { frame_str_blob(cr, f)? };
            let mut deb = SiftErrBuf::zeroed();
            // SAFETY: decodes frame `f` strings into `all + at`.
            let dst = unsafe {
                sift_f2d_gran_cc_decode_strs_into_try(
                    blob,
                    blen,
                    cnt,
                    off.as_mut_ptr(),
                    all.add(at as usize),
                    total - at + 1,
                    &mut deb,
                )
            };
            if dst != SiftStatus::Ok {
                return Err(err_from_buf(dst, &deb));
            }
            let lo = (k0 - base).max(0);
            let hi = (k1 - base).min(cnt);
            for k in lo..hi {
                let ku = k as usize;
                let dst_i = (base + k - k0) as usize;
                // SAFETY: writes `p[dst_i]` and `len[dst_i]`.
                unsafe {
                    *p.add(dst_i) = all.add((at as usize) + (off[ku] as usize));
                    *len.add(dst_i) = off[ku + 1] - off[ku];
                }
            }
            at += u64::from(off[cnt as usize]);
        }
        if !bytes_out.is_null() {
            // SAFETY: `bytes_out` is writable.
            unsafe { *bytes_out = all.cast::<c_void>() };
        }
        Ok(())
    })
}

/// # Safety
/// Called via granule trampoline for `sift_frames_strs_sel`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_frames_strs_sel(
    c: *const CChunk,
    idx: *const u32,
    n: c_int,
    p: *mut *const c_char,
    len: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let cnt_n = n.max(0) as usize;
        if cnt_n == 0 {
            return Ok(());
        }
        // SAFETY: `idx` holds `cnt_n` entries.
        let islice = unsafe { slice::from_raw_parts(idx, cnt_n) };
        let mut i = 0usize;
        while i < cnt_n {
            let frame = islice[i] / SIFT_FRAME_ROWS;
            let base = frame * SIFT_FRAME_ROWS;
            let mut off: *mut u32 = ptr::null_mut();
            let mut bytes: *mut c_char = ptr::null_mut();
            let mut fcnt: c_int = 0;
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: decodes string frame `frame`.
            let st =
                unsafe { sift_rs_frame_strs(c, frame, &mut off, &mut bytes, &mut fcnt, &mut eb) };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            let res = (|| -> Result<(), sift_host::SiftError> {
                while i < cnt_n && islice[i] / SIFT_FRAME_ROWS == frame {
                    let k = islice[i] - base;
                    if k >= fcnt as u32 {
                        return Err(corrupt_err("sift: a string rank is past its frame"));
                    }
                    // SAFETY: `k < fcnt` and `off` has `fcnt + 1` entries.
                    unsafe {
                        let o0 = *off.add(k as usize);
                        let o1 = *off.add((k as usize) + 1);
                        *p.add(i) = bytes.add(o0 as usize);
                        *len.add(i) = o1 - o0;
                    }
                    i += 1;
                }
                Ok(())
            })();
            // SAFETY: frees offset array (`bytes` stays alive for returned pointers).
            unsafe { sift_f2d_scope_free(off.cast::<c_void>()) };
            res?;
        }
        Ok(())
    })
}

/// # Safety
/// Called via granule trampoline for `sift_frames_block_strs`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_frames_block_strs(
    c: *const CChunk,
    offs: *mut *mut u32,
    bytes: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `c` is valid.
        let nn = unsafe { (*c).nnonnull } as usize;
        let mut p_arr: Vec<*const c_char> = vec![ptr::null(); nn.max(1)];
        let mut l_arr: Vec<u32> = vec![0u32; nn.max(1)];
        let mut aeb = SiftErrBuf::zeroed();
        // SAFETY: allocates output offset array in current scope.
        let o = unsafe { sift_f2d_scope_alloc((nn + 1) * 4, false, &mut aeb) }.cast::<u32>();
        if o.is_null() {
            return Err(oom_err());
        }
        let mut all: *mut c_void = ptr::null_mut();
        if nn > 0 {
            let mut feb = SiftErrBuf::zeroed();
            // SAFETY: decodes all frames `[0..nn)`.
            let fst = unsafe {
                sift_rs_frames_strs(
                    c,
                    0,
                    nn as c_int,
                    p_arr.as_mut_ptr(),
                    l_arr.as_mut_ptr(),
                    &mut all,
                    &mut feb,
                )
            };
            if fst != SiftStatus::Ok {
                return Err(err_from_buf(fst, &feb));
            }
        } else {
            let mut zeb = SiftErrBuf::zeroed();
            // SAFETY: allocates 1-byte zeroed slab for empty chunk.
            all = unsafe { sift_f2d_scope_alloc(1, true, &mut zeb) };
            if all.is_null() {
                return Err(oom_err());
            }
        }
        for (k, &ptr_k) in p_arr.iter().enumerate().take(nn) {
            // SAFETY: `ptr_k` points inside `all`.
            let rel = (ptr_k as usize) - (all as usize);
            // SAFETY: `k < nn`.
            unsafe { *o.add(k) = rel as u32 };
        }
        let end_off = if nn > 0 {
            // SAFETY: `o[nn - 1]` initialized above.
            (unsafe { *o.add(nn - 1) }) + l_arr[nn - 1]
        } else {
            0
        };
        // SAFETY: writes `o[nn]` and output pointers.
        unsafe {
            *o.add(nn) = end_off;
            *offs = o;
            *bytes = all.cast::<c_char>();
        }
        Ok(())
    })
}

/// # Safety
/// Called via granule trampoline for `sift_frame_f8_put`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_frame_f8_put(
    s: *mut CStringInfoData,
    vals: *const f64,
    cnt: c_int,
    alg: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let raw_bytes = (cnt.max(0) as usize) * 8;
        let mut planes = vec![0u8; raw_bytes];
        // SAFETY: byte-split encodes `cnt` doubles into `planes`.
        unsafe { sift_f2d_gran_bss_encode_f8(vals, cnt as u32, planes.as_mut_ptr()) };
        let mut hdr = [0u32, raw_bytes as u32, raw_bytes as u32];
        let cap = if alg > 0 {
            // SAFETY: queries compression bound.
            unsafe { sift_f2d_colz_bound(alg, raw_bytes) }
        } else {
            0
        };
        let mut buf = if cap > 0 { vec![0u8; cap] } else { Vec::new() };
        let clen = if cap > 0 {
            // SAFETY: compresses `planes` into `buf`.
            unsafe {
                sift_f2d_colz_compress(alg, 0, planes.as_ptr(), raw_bytes, buf.as_mut_ptr(), cap)
            }
        } else {
            0
        };
        if clen != 0 && clen < raw_bytes {
            hdr[0] = alg as u32;
            hdr[2] = clen as u32;
            crate::guard::host_try(|eb| {
                // SAFETY: appends header and compressed frame bytes.
                unsafe { sift_f2d_gran_sb_append(s, hdr.as_ptr().cast::<u8>(), 12, eb) }
            })?;
            crate::guard::host_try(|eb| {
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                unsafe { sift_f2d_gran_sb_append(s, buf.as_ptr(), clen, eb) }
            })?;
        } else {
            crate::guard::host_try(|eb| {
                // SAFETY: appends header and uncompressed planes.
                unsafe { sift_f2d_gran_sb_append(s, hdr.as_ptr().cast::<u8>(), 12, eb) }
            })?;
            crate::guard::host_try(|eb| {
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                unsafe { sift_f2d_gran_sb_append(s, planes.as_ptr(), raw_bytes, eb) }
            })?;
        }
        Ok(())
    })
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
    let f0 = (k0 as u32) / SIFT_FRAME_ROWS;
    let f1 = ((k1 - 1) as u32) / SIFT_FRAME_ROWS;
    for fr in f0..=f1 {
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let (p, len, cnt) = unsafe { frame_at(cr, fr)? };
        let base = (fr * SIFT_FRAME_ROWS) as c_int;
        let lo = (k0 - base).max(0);
        let hi = (k1 - base).min(cnt);
        f(p, len, cnt, base, lo, hi)?;
    }
    Ok(())
}

/// # Safety
/// Called via granule trampoline for `sift_frames_f8`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_frames_f8(
    c: *const CChunk,
    k0: c_int,
    k1: c_int,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `c` is valid.
        let cr = unsafe { &*c };
        // SAFETY: iterates covering frames for `[k0, k1)`.
        unsafe {
            for_each_frame_slice(cr, k0, k1, |p, len, cnt, base, lo, hi| {
                if len < 12 {
                    return Err(corrupt_err(
                        "sift: a frame of doubles is shorter than its header",
                    ));
                }
                // SAFETY: `len >= 12`.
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
                            format!(
                                "sift: double frame uses unavailable compression algorithm {alg}"
                            ),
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
    })
}

/// # Safety
/// Called via granule trampoline for `sift_frames_f8_sel`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_frames_f8_sel(
    c: *const CChunk,
    idx: *const u32,
    m: c_int,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let cnt_m = m.max(0) as usize;
        if cnt_m == 0 {
            return Ok(());
        }
        // SAFETY: `c` and `idx` are valid.
        let nn = unsafe { (*c).nnonnull };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let islice = unsafe { slice::from_raw_parts(idx, cnt_m) };
        let mut fbuf = [0.0f64; SIFT_FRAME_ROWS as usize];
        let mut i = 0usize;
        while i < cnt_m {
            let frame = islice[i] / SIFT_FRAME_ROWS;
            let base = (frame * SIFT_FRAME_ROWS) as c_int;
            let cnt = (SIFT_FRAME_ROWS as c_int).min(nn - base);
            crate::guard::host_try(|eb| {
                // SAFETY: decodes full frame `frame` into `fbuf`.
                unsafe { sift_rs_frames_f8(c, base, base + cnt, fbuf.as_mut_ptr(), eb) }
            })?;
            while i < cnt_m && islice[i] / SIFT_FRAME_ROWS == frame {
                let k = islice[i] - (base as u32);
                if k >= cnt as u32 {
                    return Err(corrupt_err("sift: a double rank is past its frame"));
                }
                // SAFETY: `i < cnt_m`.
                unsafe { *out.add(i) = fbuf[k as usize] };
                i += 1;
            }
        }
        Ok(())
    })
}

/// # Safety
/// Called via granule trampoline for `sift_frames_ints`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_frames_ints(
    c: *const CChunk,
    k0: c_int,
    k1: c_int,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `c` is valid.
        let cr = unsafe { &*c };
        // SAFETY: iterates covering frames for `[k0, k1)`.
        unsafe {
            for_each_frame_slice(cr, k0, k1, |p, len, cnt, base, lo, hi| {
                crate::guard::host_try(|eb| {
                    // SAFETY: decodes int range `[lo..hi)` from frame `f`.
                    sift_f2d_gran_cc_blob_ints_try(
                        p.cast::<c_char>(),
                        len,
                        cnt,
                        lo,
                        hi,
                        out.add((base + lo - k0) as usize),
                        eb,
                    )
                })
            })
        }
    })
}

/// # Safety
/// Called via granule trampoline for `sift_frames_ints_sel`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_frames_ints_sel(
    c: *const CChunk,
    idx: *const u32,
    m: c_int,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let cnt_m = m.max(0) as usize;
        if cnt_m == 0 {
            return Ok(());
        }
        // SAFETY: `c` and `idx` are valid.
        let cr = unsafe { &*c };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let islice = unsafe { slice::from_raw_parts(idx, cnt_m) };
        let mut fbuf = [0i64; SIFT_FRAME_ROWS as usize];
        let mut i = 0usize;
        while i < cnt_m {
            let frame = islice[i] / SIFT_FRAME_ROWS;
            let base = frame * SIFT_FRAME_ROWS;
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            let (p, len, cnt) = unsafe { frame_at(cr, frame)? };
            crate::guard::host_try(|eb| {
                // SAFETY: decodes frame `frame` integers into `fbuf`.
                unsafe {
                    sift_f2d_gran_cc_blob_ints_try(
                        p.cast::<c_char>(),
                        len,
                        cnt,
                        0,
                        cnt,
                        fbuf.as_mut_ptr(),
                        eb,
                    )
                }
            })?;
            while i < cnt_m && islice[i] / SIFT_FRAME_ROWS == frame {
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
    })
}

/// # Safety
/// Called via granule trampoline for `sift_frames_int_filter`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_frames_int_filter(
    c: *const CChunk,
    live: *const u64,
    dense: *mut u64,
    fn_cb: CFrameCcFn,
    arg: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `c` is valid.
        let cr = unsafe { &*c };
        let nn = cr.nnonnull as u32;
        let nframes = nn.div_ceil(SIFT_FRAME_ROWS);
        let total_words = nn.div_ceil(64) as usize;
        // SAFETY: zeroes `dense` output bitmap.
        unsafe { ptr::write_bytes(dense, 0, total_words) };
        let mut fdense = [0u64; SIFT_CFILT_DENSE_WORDS];
        let mut ok = true;
        // SAFETY: enters framed cfilt stat scope.
        unsafe { sift_f2d_gran_cfilt_framed_begin() };
        let res = (|| -> Result<(), sift_host::SiftError> {
            for f in 0..nframes {
                let base = f * SIFT_FRAME_ROWS;
                let w0 = (base >> 6) as usize;
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                let (p, len, cnt) = unsafe { frame_at(cr, f)? };
                let cntu = cnt as u32;
                let fw = cntu.div_ceil(64) as usize;
                let flive_nn = if !live.is_null() {
                    let mut acc = 0u32;
                    for w in 0..fw {
                        // SAFETY: `live` holds `total_words` u64s.
                        acc += unsafe { *live.add(w0 + w) }.count_ones();
                    }
                    if acc == 0 {
                        // SAFETY: records skipped frame stat.
                        unsafe { sift_f2d_gran_cfilt_blocks_skipped() };
                        continue;
                    }
                    acc
                } else {
                    cntu
                };
                let mut cc: *mut c_void = ptr::null_mut();
                crate::guard::host_try(|eb| {
                    // SAFETY: opens frame CC blob.
                    unsafe {
                        sift_f2d_gran_cc_blob_open_try(p.cast::<c_char>(), len, cntu, &mut cc, eb)
                    }
                })?;
                let live_ptr = if live.is_null() {
                    ptr::null()
                } else {
                    // SAFETY: `w0 <= total_words`.
                    unsafe { live.add(w0) }
                };
                // SAFETY: invokes caller compressed filter predicate callback.
                let fres = unsafe { fn_cb(cc, cntu, live_ptr, flive_nn, fdense.as_mut_ptr(), arg) };
                // SAFETY: closes CC handle.
                unsafe { sift_cc_close(cc) };
                if fres == SIFT_CFILT_UNSUPPORTED {
                    ok = false;
                    break;
                }
                if fres == SIFT_CFILT_ALL_TRUE {
                    for w in 0..fw {
                        // SAFETY: writes `dense[w0 + w]`.
                        unsafe {
                            *dense.add(w0 + w) = if live.is_null() {
                                !0u64
                            } else {
                                *live.add(w0 + w)
                            };
                        }
                    }
                    if (cntu & 63) != 0 {
                        // SAFETY: masks tail bits beyond `cntu`.
                        unsafe { *dense.add(w0 + fw - 1) &= (1u64 << (cntu & 63)) - 1 };
                    }
                } else if fres == SIFT_CFILT_BITS {
                    // SAFETY: copies `fw` result words into `dense`.
                    unsafe { ptr::copy_nonoverlapping(fdense.as_ptr(), dense.add(w0), fw) };
                }
            }
            Ok(())
        })();
        // SAFETY: exits framed cfilt stat scope.
        unsafe { sift_f2d_gran_cfilt_framed_end() };
        res?;
        // SAFETY: `ok_out` is writable.
        unsafe { *ok_out = ok };
        Ok(())
    })
}
