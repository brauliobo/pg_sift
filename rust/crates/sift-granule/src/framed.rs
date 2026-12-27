//! Framed chunks (`SIFT_ENC_FRAMED`, 256-row frames) mirroring
//! `src/col/granule/enc_frame.c`.
//!
//! Each framed chunk body starts with an 8-byte [`ChunkFrameHdr`] (`nframes`,
//! `frame_rows = 256`), followed by `nframes + 1` little-endian `u32` offsets
//! padded to 8 bytes, followed by independently encoded 8-byte-aligned frames.

use sift_codec::{
    CcAlg, CcChunk, decode_float_bss_range, decode_strs, encode_float_bss, strs_total_bytes,
};
use sift_host::{Host, SiftError};

use crate::{
    CHUNK_FRAME_HDR_SIZE, ChunkFrameHdr, FRAME_ROWS, corrupt, host_compress, host_decompress, pad8,
    put_u32_le, read_u32_le, rup8,
};

/// Encodes `nn` non-null values into `ceil(nn / 256)` independent 8-byte-padded
/// frames (`sift_frames_put`).
pub(crate) fn frames_put<F>(out: &mut Vec<u8>, nn: usize, mut put_frame: F) -> Result<(), SiftError>
where
    F: FnMut(&mut Vec<u8>, usize, usize) -> Result<(), SiftError>,
{
    let nframes = nn.div_ceil(FRAME_ROWS) as u32;
    let hdr = ChunkFrameHdr {
        nframes,
        frame_rows: FRAME_ROWS as u32,
    };
    let mut offs = vec![0u32; (nframes as usize) + 1];
    let mut frames = Vec::new();
    for f in 0..(nframes as usize) {
        let first = f * FRAME_ROWS;
        let cnt = FRAME_ROWS.min(nn - first);
        put_frame(&mut frames, first, cnt)?;
        pad8(&mut frames);
        offs[f + 1] = u32::try_from(frames.len()).map_err(|_| {
            SiftError::limit(
                "framed chunk exceeds 4 GiB",
                "Split rows into smaller granules.",
            )
        })?;
    }
    let table_bytes = rup8(((nframes as usize) + 1) * 4);
    out.extend_from_slice(&hdr.to_bytes());
    let off_start = out.len();
    for o in offs {
        put_u32_le(out, o);
    }
    out.resize(off_start + table_bytes, 0);
    out.extend_from_slice(&frames);
    Ok(())
}

/// Byte length of the header + offset table of a framed chunk of `nframes`.
#[inline]
pub(crate) const fn frame_table_len(nframes: u32) -> usize {
    CHUNK_FRAME_HDR_SIZE + rup8(((nframes as usize) + 1) * 4)
}

/// Returns `(frame_slice, cnt)` for frame `f` inside `body` (`frame_at`).
pub(crate) fn frame_at(body: &[u8], nn: usize, f: u32) -> Result<(&[u8], usize), SiftError> {
    let hdr = ChunkFrameHdr::from_bytes(body)?;
    let expected = nn.div_ceil(FRAME_ROWS) as u32;
    if hdr.frame_rows != FRAME_ROWS as u32 || hdr.nframes != expected || f >= hdr.nframes {
        return Err(corrupt(format!(
            "framed chunk of {nn} values has {} frames of {}",
            hdr.nframes, hdr.frame_rows
        )));
    }
    let table = frame_table_len(hdr.nframes);
    if body.len() < table {
        return Err(corrupt("framed chunk is shorter than its frame table"));
    }
    let lo = read_u32_le(body, CHUNK_FRAME_HDR_SIZE + (f as usize) * 4)? as usize;
    let hi = read_u32_le(body, CHUNK_FRAME_HDR_SIZE + ((f as usize) + 1) * 4)? as usize;
    if lo > hi || hi > body.len() - table {
        return Err(corrupt("frame of a framed chunk is past its end"));
    }
    let cnt = FRAME_ROWS.min(nn - (f as usize) * FRAME_ROWS);
    Ok((&body[table + lo..table + hi], cnt))
}

fn frame_str_blob(body: &[u8], nn: usize, f: u32) -> Result<(&[u8], usize), SiftError> {
    let (frame, cnt) = frame_at(body, nn, f)?;
    if frame.len() < 8 {
        return Err(corrupt("frame of strings is shorter than its length"));
    }
    let blen = read_u32_le(frame, 0)? as usize;
    if blen > frame.len() - 8 {
        return Err(corrupt(format!(
            "frame of strings of {blen} bytes does not fit its frame of {}",
            frame.len()
        )));
    }
    Ok((&frame[8..8 + blen], cnt))
}

/// Decodes one string frame `f`, returning `(offsets[0..=cnt], bytes)` (`sift_frame_strs`).
pub(crate) fn frame_strs<H: Host>(
    body: &[u8],
    nn: usize,
    f: u32,
    host: &H,
) -> Result<(Vec<u32>, Vec<u8>), SiftError> {
    let (blob, cnt) = frame_str_blob(body, nn, f)?;
    let (offs, bytes) = decode_strs(blob, cnt as u32, host)?;
    Ok((offs, bytes))
}

/// Decodes non-null string range `[k0, k1)` from only the touched frames (`sift_frames_strs`).
pub(crate) fn frames_strs_range<H: Host>(
    body: &[u8],
    nn: usize,
    k0: usize,
    k1: usize,
    host: &H,
) -> Result<(Vec<u32>, Vec<u8>), SiftError> {
    if k1 <= k0 {
        return Ok((vec![0], Vec::new()));
    }
    if k1 > nn {
        return Err(corrupt("framed string range out of bounds"));
    }
    let f0 = (k0 / FRAME_ROWS) as u32;
    let f1 = ((k1 - 1) / FRAME_ROWS) as u32;
    let mut total = 0u64;
    for f in f0..=f1 {
        let (blob, cnt) = frame_str_blob(body, nn, f)?;
        total += u64::from(strs_total_bytes(blob, cnt as u32)?);
    }
    if total > u64::from(u32::MAX) {
        return Err(corrupt("framed string range exceeds 4 GiB"));
    }
    let mut out_off = Vec::with_capacity(k1 - k0 + 1);
    let mut out_bytes = Vec::with_capacity(total as usize);
    out_off.push(0u32);
    for f in f0..=f1 {
        let base = (f as usize) * FRAME_ROWS;
        let (foff, fbytes) = frame_strs(body, nn, f, host)?;
        let cnt = foff.len() - 1;
        let lo = k0.saturating_sub(base);
        let hi = (k1 - base).min(cnt);
        for k in lo..hi {
            let s = foff[k] as usize;
            let e = foff[k + 1] as usize;
            out_bytes.extend_from_slice(&fbytes[s..e]);
            out_off.push(out_bytes.len() as u32);
        }
    }
    Ok((out_off, out_bytes))
}

/// Encodes one `FLOAT_BSS` frame (`sift_frame_f8_put`).
pub(crate) fn frame_f8_put<H: Host>(out: &mut Vec<u8>, vals: &[f64], alg: Option<CcAlg>, host: &H) {
    let raw_len = vals.len() * 8;
    let mut planes = Vec::with_capacity(raw_len);
    encode_float_bss(vals, &mut planes);
    if let Some(a) = alg
        && let Some(comp) = host_compress(host, a, &planes)
        && comp.len() < raw_len
    {
        put_u32_le(out, u32::from(a as u8));
        put_u32_le(out, raw_len as u32);
        put_u32_le(out, comp.len() as u32);
        out.extend_from_slice(&comp);
        return;
    }
    put_u32_le(out, 0);
    put_u32_le(out, raw_len as u32);
    put_u32_le(out, raw_len as u32);
    out.extend_from_slice(&planes);
}

/// Decodes non-null float range `[k0, k1)` from framed `FLOAT_BSS` (`sift_frames_f8`).
fn for_each_frame_range<T>(
    body: &[u8],
    nn: usize,
    k0: usize,
    k1: usize,
    out: &mut [T],
    err_msg: &str,
    mut on_frame: impl FnMut(&[u8], usize, usize, usize, &mut [T]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    if k1 <= k0 {
        return Ok(());
    }
    if k1 > nn || out.len() < k1 - k0 {
        return Err(corrupt(err_msg));
    }
    let f0 = (k0 / FRAME_ROWS) as u32;
    let f1 = ((k1 - 1) / FRAME_ROWS) as u32;
    for f in f0..=f1 {
        let (frame, cnt) = frame_at(body, nn, f)?;
        let base = (f as usize) * FRAME_ROWS;
        let lo = k0.saturating_sub(base);
        let hi = (k1 - base).min(cnt);
        if hi > lo {
            let dst_off = base + lo - k0;
            on_frame(frame, cnt, lo, hi, &mut out[dst_off..dst_off + (hi - lo)])?;
        }
    }
    Ok(())
}

pub(crate) fn frames_f8_range<H: Host>(
    body: &[u8],
    nn: usize,
    k0: usize,
    k1: usize,
    out: &mut [f64],
    host: &H,
) -> Result<(), SiftError> {
    for_each_frame_range(
        body,
        nn,
        k0,
        k1,
        out,
        "framed float range out of bounds",
        |frame, cnt, lo, _hi, dst| {
            if frame.len() < 12 {
                return Err(corrupt("frame of doubles is shorter than its header"));
            }
            let alg_id = read_u32_le(frame, 0)?;
            let raw_len = read_u32_le(frame, 4)? as usize;
            let comp_len = read_u32_le(frame, 8)? as usize;
            if raw_len != cnt * 8
                || comp_len > frame.len() - 12
                || (alg_id == 0 && comp_len != raw_len)
            {
                return Err(corrupt(format!(
                    "frame of {cnt} doubles claims {raw_len} bytes in {comp_len}"
                )));
            }
            let mut planes_owned;
            let planes: &[u8] = if alg_id == 0 {
                &frame[12..12 + raw_len]
            } else {
                let alg = match alg_id {
                    1 => CcAlg::Lz4,
                    2 => CcAlg::Zstd,
                    _ => {
                        return Err(corrupt(format!(
                            "frame of doubles has unknown compression algorithm {alg_id}"
                        )));
                    }
                };
                planes_owned = vec![0u8; raw_len];
                host_decompress(host, alg, &frame[12..12 + comp_len], &mut planes_owned)?;
                &planes_owned
            };
            decode_float_bss_range(planes, cnt, lo, dst)
        },
    )
}

/// Opens a `[u32 len, u32 0, 0xC5 blob]` inside a framed integer frame.
pub(crate) fn open_cc_blob<'a, H: Host>(
    p: &'a [u8],
    nvals: u32,
    host: &H,
) -> Result<(CcChunk<'a>, usize), SiftError> {
    if p.len() < 8 {
        return Err(corrupt("codec blob shorter than length prefix"));
    }
    let blen = read_u32_le(p, 0)? as usize;
    let whole = 8usize
        .checked_add(rup8(blen))
        .ok_or_else(|| corrupt("codec blob length overflow"))?;
    if whole > p.len() {
        return Err(corrupt(format!(
            "codec blob of {blen} bytes does not fit its chunk of {}",
            p.len()
        )));
    }
    let cc = CcChunk::open_rows(&p[8..8 + blen], false, nvals, host)?;
    Ok((cc, whole))
}

/// Decodes non-null integer range `[k0, k1)` from framed integers (`sift_frames_ints`).
pub(crate) fn frames_ints_range<H: Host>(
    body: &[u8],
    nn: usize,
    k0: usize,
    k1: usize,
    out: &mut [i64],
    host: &H,
) -> Result<(), SiftError> {
    for_each_frame_range(
        body,
        nn,
        k0,
        k1,
        out,
        "framed int range out of bounds",
        |frame, cnt, lo, hi, dst| {
            let (cc, _) = open_cc_blob(frame, cnt as u32, host)?;
            if lo == 0 && hi == cnt {
                cc.decode(dst)
            } else {
                cc.decode_range(lo as u32, dst)
            }
        },
    )
}
