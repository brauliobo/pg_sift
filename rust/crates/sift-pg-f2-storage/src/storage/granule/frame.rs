use super::dec::{cc_blob_ints_impl, chunks::cc_blob_open_stack};
use crate::f2::storage::abi::granule::{
    CChunk, CStringInfoData, GRANULE_FRAME_ROWS, SIFT_CFILT_ALL_TRUE, SIFT_CFILT_BITS, SIFT_CFILT_DENSE_WORDS,
    SIFT_CFILT_UNSUPPORTED, SIFT_ENC_FRAMED, maxalign64, sift_f2d_gran_cc_decode_strs_into_try,
    sift_f2d_gran_cc_strs_bytes_try, sift_f2d_gran_cfilt_blocks_skipped, sift_f2d_gran_cfilt_framed_begin,
    sift_f2d_gran_cfilt_framed_end,
};
use crate::f2::storage::common::{corrupt_err, unsupported_err};
use crate::f2::storage::granule::ScopeSlice;
use crate::storage::granule::StringSlots;
use core::ffi::{c_char, c_int, c_void};

use core::ptr;
use sift_abi::format::{SIFT_CC_ALG_LZ4, SIFT_CC_ALG_ZSTD};
use sift_host::SiftError;
const FRAME_HDR_BYTES: u32 = 8;
pub type CFramePutFn = unsafe fn(out: *mut CStringInfoData, start: c_int, cnt: c_int, arg: *mut c_void);
pub unsafe extern "C" fn sift_chunk_framed(c: *const CChunk) -> bool {
    unsafe { c.as_ref().and_then(|cr| cr.ref_.as_ref()).is_some_and(|r| (r.enc & SIFT_ENC_FRAMED) != 0) }
}
#[derive(Clone, Copy)]
pub(crate) struct Frames<'a> {
    body: &'a [u8],
    nnonnull: i32,
}
impl<'a> Frames<'a> {
    pub(crate) fn open(chunk: &'a CChunk) -> Self {
        Self { body: crate::f2::storage::granule::chunk_body_bytes(chunk), nnonnull: chunk.nnonnull }
    }
    fn at(self, f: u32) -> Result<(&'a [u8], c_int), SiftError> {
        let body = self.body;
        let size = body.len() as u32;
        if size < FRAME_HDR_BYTES {
            return Err(corrupt_err("sift: a framed chunk is shorter than its header"));
        }
        let u32_at = |off: usize| sift_abi::bytes::u32_at(body, off);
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
        let blen = sift_abi::bytes::u32_at(bytes, 0) as usize;
        if blen > avail - 8 {
            return Err(corrupt_err(format!(
                "sift: a frame of strings of {blen} bytes does not fit its chunk of {avail}"
            )));
        }
        Ok((&bytes[8..8 + blen], count))
    }
}
pub(crate) fn sift_rs_frames_put(
    s: &mut CStringInfoData,
    nn: c_int,
    put_fn: impl Fn(&mut CStringInfoData, c_int, c_int) -> Result<(), SiftError>,
) -> Result<(), sift_host::SiftError> {
    use crate::f2::storage::granule::enc::{sb_append, sb_append_raw, sb_free, sb_init, sb_pad8};
    let nframes = (nn.max(0) as u32).div_ceil(GRANULE_FRAME_ROWS);
    let mut off = vec![0u32; (nframes as usize) + 1];
    let mut frames = CStringInfoData { data: ptr::null_mut(), len: 0, maxlen: 0, cursor: 0, pad: 0 };
    sb_init(&mut frames)?;
    let res = (|| -> Result<(), sift_host::SiftError> {
        for f in 0..nframes {
            let start = (f * GRANULE_FRAME_ROWS) as i32;
            let cnt = (GRANULE_FRAME_ROWS as i32).min(nn - start);
            put_fn(&mut frames, start, cnt)?;
            sb_pad8(&mut frames)?;
            off[(f as usize) + 1] = frames.len as u32;
        }
        let hdr = [nframes, GRANULE_FRAME_ROWS];
        let table = maxalign64(u64::from(nframes + 1) * 4) as usize;
        let raw_tbl = ((nframes as usize) + 1) * 4;
        sb_append_raw(s, &hdr)?;
        sb_append_raw(s, &off)?;
        if table > raw_tbl {
            let pad = [0u8; 8];
            sb_append(s, &pad[..table - raw_tbl])?;
        }
        sb_append(s, crate::f2::storage::granule::sb_bytes(&frames))?;
        Ok(())
    })();
    sb_free(&mut frames);
    res
}
pub(crate) fn sift_rs_frame_strs(c: Frames<'_>, f: u32) -> Result<crate::storage::granule::DecodedStrings, SiftError> {
    let (blob, cnt) = c.strings(f)?;
    crate::storage::granule::DecodedStrings::decode(blob, cnt as u32, None)
}
/// Decodes the frames that hold the strings `[k0, k1)` into one buffer and reports where each string starts in it.
fn decode_frames(
    c: Frames<'_>,
    k0: c_int,
    k1: c_int,
    mut put: impl FnMut(usize, usize, u32),
) -> Result<ScopeSlice<u8>, sift_host::SiftError> {
    unsafe {
        let cr = c;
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
        let all = crate::f2::storage::common::scope_alloc_huge((total + 1) as usize)?.leak().as_mut_ptr().cast::<u8>();
        sift_pg_base::zero::zero_slice(all, (total + 1) as usize);
        let mut all = ScopeSlice::adopt(core::ptr::slice_from_raw_parts_mut(all, (total + 1) as usize).as_mut())?;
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
                all.as_mut_ptr().add(at as usize).cast::<c_char>(),
                total - at + 1
            ))?;
            let lo = (k0 - base).max(0);
            let hi = (k1 - base).min(cnt);
            for k in lo..hi {
                let ku = k as usize;
                let dst_i = (base + k - k0) as usize;
                put(dst_i, at as usize + off[ku] as usize, off[ku + 1] - off[ku]);
            }
            at += u64::from(off[cnt as usize]);
        }
        Ok(all)
    }
}
pub(crate) fn sift_rs_frames_strs(
    c: Frames<'_>,
    k0: c_int,
    k1: c_int,
    out: StringSlots<'_>,
) -> Result<Option<ScopeSlice<u8>>, sift_host::SiftError> {
    if k1 <= k0 {
        return Ok(None);
    }
    let mut starts = vec![0usize; (k1 - k0) as usize];
    let all = decode_frames(c, k0, k1, |i, start, size| {
        starts[i] = start;
        out.lengths[i].write(size);
    })?;
    for (slot, &start) in out.pointers.iter_mut().zip(&starts) {
        slot.write(all[start..].as_ptr().cast());
    }
    Ok(Some(all))
}
pub(crate) fn sift_rs_frames_strs_sel(
    c: Frames<'_>,
    idx: &[u32],
    mut out: StringSlots<'_>,
) -> Result<(), sift_host::SiftError> {
    {
        let mut i = 0usize;
        for grp in idx.chunk_by(|a, b| a / GRANULE_FRAME_ROWS == b / GRANULE_FRAME_ROWS) {
            let frame = grp[0] / GRANULE_FRAME_ROWS;
            let base = frame * GRANULE_FRAME_ROWS;
            let strings = sift_rs_frame_strs(c, frame)?;
            let fcnt = strings.len();
            let offsets = &strings.offsets;
            let bytes = strings.bytes.leak();
            for &idx_val in grp {
                let k = idx_val - base;
                if k >= fcnt as u32 {
                    return Err(corrupt_err("sift: a string rank is past its frame"));
                }
                let o0 = offsets[k as usize];
                let o1 = offsets[k as usize + 1];
                out.put(i, &bytes[o0 as usize..o1 as usize]);
                i += 1;
            }
        }
        Ok(())
    }
}
pub(crate) fn sift_rs_frames_block_strs(
    c: Frames<'_>,
) -> Result<(ScopeSlice<u32>, ScopeSlice<u8>), sift_host::SiftError> {
    let nn = c.nnonnull as usize;
    let mut offsets = ScopeSlice::<u32>::zeroed(nn + 1)?;
    if nn == 0 {
        return Ok((offsets, ScopeSlice::zeroed(1)?));
    }
    let all = decode_frames(c, 0, nn as i32, |i, start, size| {
        offsets[i] = start as u32;
        offsets[i + 1] = start as u32 + size;
    })?;
    Ok((offsets, all))
}
pub(crate) fn sift_rs_frame_f8_put(s: &mut CStringInfoData, vals: &[f64], alg: c_int) -> Result<(), SiftError> {
    use crate::f2::storage::granule::enc::{sb_append, sb_append_raw};
    let raw_bytes = vals.len() * 8;
    let mut planes = vec![0u8; raw_bytes];
    sift_simd::codec::bss_encode_f8(vals, &mut planes);
    let mut hdr = [0u32, raw_bytes as u32, raw_bytes as u32];
    let cap = if alg > 0 { sift_pg_base::colz::bound(alg as u8, raw_bytes) } else { 0 };
    let mut buf = vec![0u8; cap];
    let clen =
        if cap > 0 { crate::f2::storage::abi::granule_gp::host_colz_compress(alg, 0, &planes, &mut buf) } else { 0 };
    if clen != 0 && clen < raw_bytes {
        hdr[0] = alg as u32;
        hdr[2] = clen as u32;
        sb_append_raw(s, &hdr)?;
        sb_append(s, &buf[..clen])?;
    } else {
        sb_append_raw(s, &hdr)?;
        sb_append(s, &planes)?;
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
    for_each_frame_slice(cr, k0, k1, |bytes, cnt, base, lo, hi| {
        let len = bytes.len() as u32;
        if len < 12 {
            return Err(corrupt_err("sift: a frame of doubles is shorter than its header"));
        }
        let (alg, raw_len, comp_len) =
            (sift_abi::bytes::u32_at(bytes, 0), sift_abi::bytes::u32_at(bytes, 4), sift_abi::bytes::u32_at(bytes, 8));
        if raw_len != (cnt as u32) * 8 || comp_len > len - 12 || (alg == 0 && comp_len != raw_len) {
            return Err(corrupt_err(format!("sift: a frame of {cnt} doubles claims {raw_len} bytes in {comp_len}")));
        }
        let mut planes = vec![0u8; (raw_len as usize) + 8];
        if alg == 0 {
            planes[..raw_len as usize].copy_from_slice(&bytes[12..12 + raw_len as usize]);
        } else {
            if alg != u32::from(SIFT_CC_ALG_LZ4) && alg != u32::from(SIFT_CC_ALG_ZSTD) {
                return Err(corrupt_err(format!("sift: a frame of doubles has unknown compression algorithm {alg}")));
            }
            if !sift_pg_base::colz::available(alg as u8) {
                return Err(unsupported_err(
                    format!("sift: double frame uses unavailable compression algorithm {alg}"),
                    "Build pg_sift with support for the compression library that wrote the section.",
                ));
            }
            if sift_pg_base::colz::decompress(
                alg as u8,
                &bytes[12..12 + comp_len as usize],
                &mut planes[..raw_len as usize],
            )
            .is_err()
            {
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
fn frames_select<T: Copy + Default>(
    idx: &[u32],
    dst: &mut [T],
    err_msg: &'static str,
    mut decode_frame: impl FnMut(u32, u32, &mut [T; GRANULE_FRAME_ROWS as usize]) -> Result<u32, sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    let mut fbuf = [T::default(); GRANULE_FRAME_ROWS as usize];
    let mut i = 0usize;
    for grp in idx.chunk_by(|a, b| a / GRANULE_FRAME_ROWS == b / GRANULE_FRAME_ROWS) {
        let frame = grp[0] / GRANULE_FRAME_ROWS;
        let base = frame * GRANULE_FRAME_ROWS;
        let cnt = decode_frame(frame, base, &mut fbuf)?;
        for &idx_val in grp {
            let k = idx_val - base;
            if k >= cnt {
                return Err(corrupt_err(err_msg));
            }
            dst[i] = fbuf[k as usize];
            i += 1;
        }
    }
    Ok(())
}
pub(crate) fn sift_rs_frames_f8_sel(c: Frames<'_>, idx: &[u32], out: &mut [f64]) -> Result<(), sift_host::SiftError> {
    let nn = c.nnonnull;
    frames_select(idx, out, "sift: a double rank is past its frame", |_frame, base, fbuf| {
        if base >= nn as u32 {
            return Err(corrupt_err("sift: a double rank is past its frame"));
        }
        let base_i = base as i32;
        let cnt = (GRANULE_FRAME_ROWS as i32).min(nn - base_i);
        sift_rs_frames_f8(c, base_i, base_i + cnt, fbuf)?;
        Ok(cnt as u32)
    })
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
    frames_select(idx, out, "sift: an integer rank is past its frame", |frame, _base, fbuf| {
        let (bytes, cnt) = c.at(frame)?;
        cc_blob_ints_impl(bytes, cnt as u32, 0, cnt, fbuf)?;
        Ok(cnt as u32)
    })
}
pub(crate) fn sift_rs_frames_int_filter(
    cr: Frames<'_>,
    live: Option<&[u64]>,
    dense: &mut [u64],
    mut fn_cb: impl FnMut(&sift_codec::CcChunk<'_>, Option<&[u64]>, u32, &mut [u64]) -> c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let nn = cr.nnonnull as u32;
        let nframes = nn.div_ceil(GRANULE_FRAME_ROWS);
        let total_words = nn.div_ceil(64) as usize;
        let dense = &mut dense[..total_words];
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
                let mask = live.map(|bits| &bits[w0..w0 + fw]);
                let flive_nn = if let Some(mask) = mask {
                    let acc: u32 = mask.iter().map(|word| word.count_ones()).sum();
                    if acc == 0 {
                        sift_f2d_gran_cfilt_blocks_skipped();
                        continue;
                    }
                    acc
                } else {
                    cntu
                };
                let chunk = cc_blob_open_stack(bytes, cntu)?;
                let fres = fn_cb(&chunk, mask, flive_nn, &mut fdense[..fw]);
                if fres == SIFT_CFILT_UNSUPPORTED {
                    ok = false;
                    break;
                }
                if fres == SIFT_CFILT_ALL_TRUE {
                    let words = &mut dense[w0..w0 + fw];
                    if let Some(mask) = mask {
                        words.copy_from_slice(mask);
                    } else {
                        words.fill(u64::MAX);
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
        Ok(ok)
    }
}
