use super::dec::{cc_blob_ints_impl, chunks::cc_blob_open_impl};
use crate::f2::storage::abi::base::{
    sift_colz_compress, sift_colz_decompress, sift_f2d_colz_available, sift_f2d_colz_bound,
};
use crate::f2::storage::abi::granule::{
    CChunk, CStringInfoData, GRANULE_FRAME_ROWS, SIFT_CFILT_ALL_TRUE, SIFT_CFILT_BITS, SIFT_CFILT_DENSE_WORDS,
    SIFT_CFILT_UNSUPPORTED, SIFT_ENC_FRAMED, maxalign64, sift_cc_close, sift_f2d_gran_cc_decode_strs_dict_try,
    sift_f2d_gran_cc_decode_strs_into_try, sift_f2d_gran_cc_strs_bytes_try, sift_f2d_gran_cfilt_blocks_skipped,
    sift_f2d_gran_cfilt_framed_begin, sift_f2d_gran_cfilt_framed_end, sift_f2d_gran_sb_append, sift_f2d_gran_sb_init,
    sift_f2d_gran_sb_pad8, sift_f2d_gran_sb_spaces, sift_f2d_scope_free,
};
use crate::f2::storage::common::{corrupt_err, unsupported_err};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::format::{SIFT_CC_ALG_LZ4, SIFT_CC_ALG_ZSTD};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::host_result;
const FRAME_HDR_BYTES: u32 = 8;
pub type CFramePutFn = unsafe fn(out: *mut CStringInfoData, start: c_int, cnt: c_int, arg: *mut c_void);
pub unsafe extern "C" fn sift_chunk_framed(c: *const CChunk) -> bool {
    if c.is_null() {
        return false;
    }
    let cr = unsafe { &*c };
    if cr.ref_.is_null() {
        return false;
    }
    (unsafe { &*cr.ref_ }.enc & SIFT_ENC_FRAMED) != 0
}
#[derive(Clone, Copy)]
pub(crate) struct Frames<'a> {
    body: &'a [u8],
    nnonnull: i32,
}
impl<'a> Frames<'a> {
    pub(crate) unsafe fn open(chunk: &'a CChunk) -> Self {
        let body = unsafe { opt_slice(chunk.body.cast(), chunk.body_len as usize) };
        Self { body, nnonnull: chunk.nnonnull }
    }
    fn at(self, f: u32) -> Result<(&'a [u8], c_int), SiftError> {
        let body = self.body;
        let size = body.len() as u32;
        if size < FRAME_HDR_BYTES {
            return Err(corrupt_err("sift: a framed chunk is shorter than its header"));
        }
        let u32_at = |off: usize| u32::from_ne_bytes(body[off..off + 4].try_into().unwrap());
        let (nframes, frame_rows) = (u32_at(0), u32_at(4));
        let expect_nf = (self.nnonnull as u32).div_ceil(GRANULE_FRAME_ROWS);
        if frame_rows != GRANULE_FRAME_ROWS || nframes != expect_nf || f >= nframes {
            return Err(corrupt_err(format!(
                "sift: a framed chunk of {} values has {nframes} frames of {frame_rows}",
                self.nnonnull
            )));
        }
        let table = FRAME_HDR_BYTES + (maxalign64(u64::from(nframes + 1) * 4) as u32);
        if size < table {
            return Err(corrupt_err("sift: a framed chunk is shorter than its table of frames"));
        }
        let off = (FRAME_HDR_BYTES + f * 4) as usize;
        let (lo, hi) = (u32_at(off), u32_at(off + 4));
        if lo > hi || hi > size - table {
            return Err(corrupt_err("sift: a frame of a framed chunk is past its end"));
        }
        let cnt = (GRANULE_FRAME_ROWS as i32).min(self.nnonnull - ((f * GRANULE_FRAME_ROWS) as i32));
        Ok((&body[(table + lo) as usize..(table + hi) as usize], cnt))
    }
    fn strings(self, f: u32) -> Result<(&'a [u8], c_int), SiftError> {
        let (bytes, count) = self.at(f)?;
        let avail = bytes.len();
        if avail < 8 {
            return Err(corrupt_err("sift: a frame of strings is shorter than its length"));
        }
        let blen = u32::from_ne_bytes(bytes[..4].try_into().unwrap()) as usize;
        if blen > avail - 8 {
            return Err(corrupt_err(format!(
                "sift: a frame of strings of {blen} bytes does not fit its chunk of {avail}"
            )));
        }
        Ok((&bytes[8..8 + blen], count))
    }
}
pub(crate) unsafe fn sift_rs_frames_put(
    s: *mut CStringInfoData,
    nn: c_int,
    put_fn: impl Fn(&mut CStringInfoData, c_int, c_int) -> Result<(), SiftError>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nframes = (nn.max(0) as u32).div_ceil(GRANULE_FRAME_ROWS);
        let mut off = vec![0u32; (nframes as usize) + 1];
        let mut frames = CStringInfoData { data: ptr::null_mut(), len: 0, maxlen: 0, cursor: 0, pad: 0 };
        host_result!(sift_f2d_gran_sb_init(&mut frames))?;
        let res = (|| -> Result<(), sift_host::SiftError> {
            for f in 0..nframes {
                let start = (f * GRANULE_FRAME_ROWS) as i32;
                let cnt = (GRANULE_FRAME_ROWS as i32).min(nn - start);
                put_fn(&mut frames, start, cnt)?;
                sift_pg_base::host_result!(sift_f2d_gran_sb_pad8(&mut frames))?;
                off[(f as usize) + 1] = frames.len as u32;
            }
            let hdr = [nframes, GRANULE_FRAME_ROWS];
            let table = maxalign64(u64::from(nframes + 1) * 4) as usize;
            let raw_tbl = ((nframes as usize) + 1) * 4;
            sift_pg_base::host_result!(sift_f2d_gran_sb_append(s, hdr.as_ptr().cast::<u8>(), 8))?;
            sift_pg_base::host_result!(sift_f2d_gran_sb_append(s, off.as_ptr().cast::<u8>(), raw_tbl))?;
            if table > raw_tbl {
                sift_pg_base::host_result!(sift_f2d_gran_sb_spaces(s, (table - raw_tbl) as i32))?;
            }
            sift_pg_base::host_result!(sift_f2d_gran_sb_append(s, frames.data.cast::<u8>(), frames.len as usize))?;
            Ok(())
        })();
        sift_f2d_scope_free(frames.data.cast());
        res
    }
}
pub(crate) fn sift_rs_frame_strs(c: Frames<'_>, f: u32) -> Result<(*mut u32, *mut c_char, i32), SiftError> {
    let (blob, cnt) = c.strings(f)?;
    let (mut off, mut bytes) = (ptr::null_mut(), ptr::null_mut());
    unsafe {
        host_result!(sift_f2d_gran_cc_decode_strs_dict_try(
            blob.as_ptr(),
            blob.len() as u32,
            cnt,
            &mut off,
            &mut bytes
        ))?;
    }
    Ok((off, bytes, cnt))
}
pub(crate) unsafe fn sift_rs_frames_strs(
    c: Frames<'_>,
    k0: c_int,
    k1: c_int,
    p: *mut *const c_char,
    len: *mut u32,
    bytes_out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if k1 <= k0 {
            return Ok(());
        }
        let cr = c;
        let p = opt_slice_mut(p, (k1 - k0) as usize);
        let len = opt_slice_mut(len, (k1 - k0) as usize);
        let f0 = (k0 as u32) / GRANULE_FRAME_ROWS;
        let f1 = ((k1 - 1) as u32) / GRANULE_FRAME_ROWS;
        let mut total = 0u64;
        for f in f0..=f1 {
            let (blob, cnt) = cr.strings(f)?;
            let b = sift_pg_base::guard::host_out(0u64, |output, eb| {
                sift_f2d_gran_cc_strs_bytes_try(blob.as_ptr(), blob.len() as u32, cnt, output, eb)
            })?;
            total += b;
        }
        if total > u64::from(u32::MAX) {
            return Err(corrupt_err(format!(
                "sift: the strings of {} frames are {total} bytes, more than a chunk holds",
                f1 - f0 + 1
            )));
        }
        let all = crate::f2::storage::common::scope_alloc_huge((total + 1) as usize)?.cast::<c_char>();
        let mut at = 0u64;
        let mut off = [0u32; (GRANULE_FRAME_ROWS as usize) + 1];
        for f in f0..=f1 {
            let base = (f * GRANULE_FRAME_ROWS) as i32;
            let (blob, cnt) = cr.strings(f)?;
            sift_pg_base::host_result!(sift_f2d_gran_cc_decode_strs_into_try(
                blob.as_ptr(),
                blob.len() as u32,
                cnt,
                off.as_mut_ptr(),
                all.add(at as usize),
                total - at + 1
            ))?;
            let lo = (k0 - base).max(0);
            let hi = (k1 - base).min(cnt);
            for k in lo..hi {
                let ku = k as usize;
                let dst_i = (base + k - k0) as usize;
                p[dst_i] = all.add((at as usize) + (off[ku] as usize));
                len[dst_i] = off[ku + 1] - off[ku];
            }
            at += u64::from(off[cnt as usize]);
        }
        if !bytes_out.is_null() {
            *bytes_out = all.cast();
        }
        Ok(())
    }
}
pub(crate) fn sift_rs_frames_strs_sel(
    c: Frames<'_>,
    idx: &[u32],
    p: &mut [*const c_char],
    len: &mut [u32],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut i = 0usize;
        for grp in idx.chunk_by(|a, b| a / GRANULE_FRAME_ROWS == b / GRANULE_FRAME_ROWS) {
            let frame = grp[0] / GRANULE_FRAME_ROWS;
            let base = frame * GRANULE_FRAME_ROWS;
            let (off, bytes, fcnt) = sift_rs_frame_strs(c, frame)?;
            let offsets = opt_slice(off, fcnt as usize + 1);
            let res = (|| -> Result<(), sift_host::SiftError> {
                for &idx_val in grp {
                    let k = idx_val - base;
                    if k >= fcnt as u32 {
                        return Err(corrupt_err("sift: a string rank is past its frame"));
                    }
                    let o0 = offsets[k as usize];
                    let o1 = offsets[k as usize + 1];
                    p[i] = bytes.add(o0 as usize);
                    len[i] = o1 - o0;
                    i += 1;
                }
                Ok(())
            })();
            sift_f2d_scope_free(off.cast());
            res?;
        }
        Ok(())
    }
}
pub(crate) fn sift_rs_frames_block_strs(
    c: Frames<'_>,
    offs: &mut *mut u32,
    bytes: &mut *mut c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nn = c.nnonnull as usize;
        let mut p_arr: Vec<*const c_char> = vec![ptr::null(); nn.max(1)];
        let mut l_arr: Vec<u32> = vec![0u32; nn.max(1)];
        let o = crate::f2::storage::common::scope_alloc((nn + 1) * 4, false)?.cast::<u32>();
        let mut all = ptr::null_mut();
        if nn > 0 {
            sift_rs_frames_strs(c, 0, nn as i32, p_arr.as_mut_ptr(), l_arr.as_mut_ptr(), &mut all)?;
        } else {
            all = crate::f2::storage::common::scope_alloc(1, true)?;
        }
        let offsets = opt_slice_mut(o, nn + 1);
        for (k, &ptr_k) in p_arr.iter().enumerate().take(nn) {
            let rel = (ptr_k as usize) - (all as usize);
            offsets[k] = rel as u32;
        }
        let end_off = if nn > 0 { offsets[nn - 1] + l_arr[nn - 1] } else { 0 };
        offsets[nn] = end_off;
        *offs = o;
        *bytes = all.cast::<c_char>();
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_frame_f8_put(s: &mut CStringInfoData, vals: &[f64], alg: c_int) -> Result<(), SiftError> {
    let raw_bytes = vals.len() * 8;
    let mut planes = vec![0u8; raw_bytes];
    sift_simd::codec::bss_encode_f8(vals, &mut planes);
    let mut hdr = [0u32, raw_bytes as u32, raw_bytes as u32];
    unsafe {
        let cap = if alg > 0 { sift_f2d_colz_bound(alg, raw_bytes) } else { 0 };
        let mut buf = vec![0u8; cap];
        let clen =
            if cap > 0 { sift_colz_compress(alg, 0, planes.as_ptr(), raw_bytes, buf.as_mut_ptr(), cap) } else { 0 };
        if clen != 0 && clen < raw_bytes {
            hdr[0] = alg as u32;
            hdr[2] = clen as u32;
            host_result!(sift_f2d_gran_sb_append(s, hdr.as_ptr().cast::<u8>(), 12))?;
            host_result!(sift_f2d_gran_sb_append(s, buf.as_ptr(), clen))?;
        } else {
            host_result!(sift_f2d_gran_sb_append(s, hdr.as_ptr().cast::<u8>(), 12))?;
            host_result!(sift_f2d_gran_sb_append(s, planes.as_ptr(), raw_bytes))?;
        }
    }
    Ok(())
}
fn for_each_frame_slice(
    cr: Frames<'_>,
    k0: c_int,
    k1: c_int,
    mut f: impl FnMut(&[u8], c_int, c_int, c_int, c_int) -> Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    if k1 <= k0 {
        return Ok(());
    }
    let f0 = (k0 as u32) / GRANULE_FRAME_ROWS;
    let f1 = ((k1 - 1) as u32) / GRANULE_FRAME_ROWS;
    for fr in f0..=f1 {
        let (p, cnt) = cr.at(fr)?;
        let base = (fr * GRANULE_FRAME_ROWS) as i32;
        let lo = (k0 - base).max(0);
        let hi = (k1 - base).min(cnt);
        f(p, cnt, base, lo, hi)?;
    }
    Ok(())
}
pub(crate) fn sift_rs_frames_f8(
    cr: Frames<'_>,
    k0: c_int,
    k1: c_int,
    out: &mut [f64],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        for_each_frame_slice(cr, k0, k1, |bytes, cnt, base, lo, hi| {
            let len = bytes.len() as u32;
            let p = bytes.as_ptr();
            if len < 12 {
                return Err(corrupt_err("sift: a frame of doubles is shorter than its header"));
            }
            let (alg, raw_len, comp_len) = (
                ptr::read_unaligned(p.cast::<u32>()),
                ptr::read_unaligned(p.add(4).cast::<u32>()),
                ptr::read_unaligned(p.add(8).cast::<u32>()),
            );
            if raw_len != (cnt as u32) * 8 || comp_len > len - 12 || (alg == 0 && comp_len != raw_len) {
                return Err(corrupt_err(format!(
                    "sift: a frame of {cnt} doubles claims {raw_len} bytes in {comp_len}"
                )));
            }
            let mut planes = vec![0u8; (raw_len as usize) + 8];
            if alg == 0 {
                sift_pg_base::guard::copy_opt(p.add(12), planes.as_mut_ptr(), raw_len as usize);
            } else {
                if alg != u32::from(SIFT_CC_ALG_LZ4) && alg != u32::from(SIFT_CC_ALG_ZSTD) {
                    return Err(corrupt_err(format!(
                        "sift: a frame of doubles has unknown compression algorithm {alg}"
                    )));
                }
                if !sift_f2d_colz_available(alg as i32) {
                    return Err(unsupported_err(
                        format!("sift: double frame uses unavailable compression algorithm {alg}"),
                        "Build pg_sift with support for the compression library that wrote the section.",
                    ));
                }
                if !sift_colz_decompress(
                    alg as i32,
                    p.add(12),
                    comp_len as usize,
                    planes.as_mut_ptr(),
                    raw_len as usize,
                ) {
                    return Err(corrupt_err("sift: a frame of doubles does not inflate to its length"));
                }
            }
            if hi > lo {
                let off = (base + lo - k0) as usize;
                sift_simd::codec::bss_decode_f8(
                    &planes,
                    cnt as usize,
                    lo as usize,
                    &mut out[off..off + (hi - lo) as usize],
                );
            }
            Ok(())
        })
    }
}
pub(crate) fn sift_rs_frames_f8_sel(c: Frames<'_>, idx: &[u32], out: &mut [f64]) -> Result<(), sift_host::SiftError> {
    let nn = c.nnonnull;
    let mut fbuf = [0.0f64; GRANULE_FRAME_ROWS as usize];
    let mut i = 0usize;
    for grp in idx.chunk_by(|a, b| a / GRANULE_FRAME_ROWS == b / GRANULE_FRAME_ROWS) {
        let frame = grp[0] / GRANULE_FRAME_ROWS;
        let base = (frame * GRANULE_FRAME_ROWS) as i32;
        if grp[0] >= nn as u32 {
            return Err(corrupt_err("sift: a double rank is past its frame"));
        }
        let cnt = (GRANULE_FRAME_ROWS as i32).min(nn - base);
        sift_rs_frames_f8(c, base, base + cnt, &mut fbuf)?;
        for &idx_val in grp {
            let k = idx_val - (base as u32);
            if k >= cnt as u32 {
                return Err(corrupt_err("sift: a double rank is past its frame"));
            }
            out[i] = fbuf[k as usize];
            i += 1;
        }
    }
    Ok(())
}
pub(crate) fn sift_rs_frames_ints(
    cr: Frames<'_>,
    k0: c_int,
    k1: c_int,
    out: &mut [i64],
) -> Result<(), sift_host::SiftError> {
    for_each_frame_slice(cr, k0, k1, |bytes, cnt, base, lo, hi| {
        let off = (base + lo - k0) as usize;
        cc_blob_ints_impl(bytes, cnt as u32, lo, hi, &mut out[off..off + (hi - lo) as usize])
    })
}
pub(crate) fn sift_rs_frames_ints_sel(c: Frames<'_>, idx: &[u32], out: &mut [i64]) -> Result<(), sift_host::SiftError> {
    let mut fbuf = [0i64; GRANULE_FRAME_ROWS as usize];
    let mut i = 0usize;
    for grp in idx.chunk_by(|a, b| a / GRANULE_FRAME_ROWS == b / GRANULE_FRAME_ROWS) {
        let frame = grp[0] / GRANULE_FRAME_ROWS;
        let base = frame * GRANULE_FRAME_ROWS;
        let (bytes, cnt) = c.at(frame)?;
        cc_blob_ints_impl(bytes, cnt as u32, 0, cnt, &mut fbuf)?;
        for &idx_val in grp {
            let k = idx_val - base;
            if k >= cnt as u32 {
                return Err(corrupt_err("sift: an integer rank is past its frame"));
            }
            out[i] = fbuf[k as usize];
            i += 1;
        }
    }
    Ok(())
}
pub(crate) unsafe fn sift_rs_frames_int_filter(
    c: *const CChunk,
    live: *const u64,
    dense: *mut u64,
    mut fn_cb: impl FnMut(*mut sift_abi::handles::SiftCc, u32, *const u64, u32, *mut u64) -> c_int,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let cr = Frames::open(&*c);
        let nn = cr.nnonnull as u32;
        let nframes = nn.div_ceil(GRANULE_FRAME_ROWS);
        let total_words = nn.div_ceil(64) as usize;
        let dense = opt_slice_mut(dense, total_words);
        dense.fill(0);
        let mut fdense = [0u64; SIFT_CFILT_DENSE_WORDS];
        let mut ok = true;
        sift_f2d_gran_cfilt_framed_begin();
        let res = (|| -> Result<(), sift_host::SiftError> {
            for f in 0..nframes {
                let base = f * GRANULE_FRAME_ROWS;
                let w0 = (base >> 6) as usize;
                let (bytes, cnt) = cr.at(f)?;
                let cntu = cnt as u32;
                let fw = cntu.div_ceil(64) as usize;
                let flive_nn = if !live.is_null() {
                    let acc: u32 = opt_slice(live.add(w0), fw).iter().map(|word| word.count_ones()).sum();
                    if acc == 0 {
                        sift_f2d_gran_cfilt_blocks_skipped();
                        continue;
                    }
                    acc
                } else {
                    cntu
                };
                let cc = cc_blob_open_impl(bytes, cntu, None)?;
                let live_ptr = if live.is_null() { ptr::null() } else { live.add(w0) };
                let fres = fn_cb(cc, cntu, live_ptr, flive_nn, fdense.as_mut_ptr());
                sift_cc_close(cc);
                if fres == SIFT_CFILT_UNSUPPORTED {
                    ok = false;
                    break;
                }
                if fres == SIFT_CFILT_ALL_TRUE {
                    let words = &mut dense[w0..w0 + fw];
                    if live.is_null() {
                        words.fill(u64::MAX);
                    } else {
                        words.copy_from_slice(opt_slice(live.add(w0), fw));
                    }
                    if (cntu & 63) != 0 {
                        words[fw - 1] &= (1u64 << (cntu & 63)) - 1;
                    }
                } else if fres == SIFT_CFILT_BITS {
                    dense[w0..w0 + fw].copy_from_slice(&fdense[..fw]);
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
