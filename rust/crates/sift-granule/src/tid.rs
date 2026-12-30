//! `_tid` chunk encoder and decoder (`SIFT_CENC_TID_BLOCK`) mirroring
//! `src/col/granule/tid.c`.
//!
//! Supports all 5 heap-block modes (`SEQ_DELTA`, `BLK_DICT`, `PFOR_MINI` with
//! optional zstd stream, `LINEAR`, `BLK_BITMAP`) and raw or guessed-delta
//! zigzag offsets (`SIFT_TID_OFFS_GUESSED`).

use sift_codec::{CcAlg, CcChunk, CcKind, decode_bits, encode_bits, encode_chunk};
use sift_host::{Host, SiftError};

use crate::{
    CENC_TID_BLOCK, CHUNK_ALL_VALID, ChunkOpts, ChunkRef, CompressTier, cc_policy_tier, corrupt,
    host_alg_available, host_compress, host_decompress, pad8, put_u16_le, put_u32_le, read_u16_le,
    read_u32_le, rup8,
};

pub(crate) const TID_MODE_SEQ_DELTA: u8 = 1;
pub(crate) const TID_MODE_BLK_DICT: u8 = 2;
pub(crate) const TID_MODE_PFOR_MINI: u8 = 3;
pub(crate) const TID_MODE_LINEAR: u8 = 4;
pub(crate) const TID_MODE_BLK_BITMAP: u8 = 5;

pub(crate) const TID_OFFS_GUESSED: u8 = 1 << 0;
pub(crate) const TID_PFOR_ZSTD: u8 = 1 << 1;

const TID_MINI: usize = 128;
const TID_PATCH_BYTES: usize = 6;
const TID_PATCH_MAX: usize = 8;
const TID_DICT_MAX: usize = 2048;
const TID_BITMAP_BITS: u32 = 1 << 24;
const TID_ZSTD_MIN: usize = 512;

/// 8-byte header of a `SIFT_CENC_TID_BLOCK` chunk (`SiftTidBlockHeader`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct TidBlockHeader {
    pub mode: u8,
    pub flags: u8,
    pub param0: u16,
    pub n_patches: u32,
}

impl TidBlockHeader {
    pub const SIZE: usize = 8;

    pub fn to_bytes(self) -> [u8; Self::SIZE] {
        let mut b = [0u8; Self::SIZE];
        b[0] = self.mode;
        b[1] = self.flags;
        b[2..4].copy_from_slice(&self.param0.to_le_bytes());
        b[4..8].copy_from_slice(&self.n_patches.to_le_bytes());
        b
    }

    pub fn from_bytes(buf: &[u8]) -> Result<Self, SiftError> {
        if buf.len() < Self::SIZE {
            return Err(corrupt("_tid chunk is shorter than its header"));
        }
        Ok(Self {
            mode: buf[0],
            flags: buf[1],
            param0: read_u16_le(buf, 2)?,
            n_patches: read_u32_le(buf, 4)?,
        })
    }
}

use sift_abi::varint::{unzigzag, zigzag};

#[inline]
const fn bits_for(v: u64) -> u32 {
    if v == 0 { 0 } else { 64 - v.leading_zeros() }
}

#[inline]
fn offset_guess(blk: &[u32], offs: &[i64], i: usize) -> i64 {
    if i > 0 && blk[i] == blk[i - 1] {
        offs[i - 1] + 1
    } else {
        1
    }
}

fn cc_blob_put_ints<H: Host>(
    out: &mut Vec<u8>,
    vals: &[i64],
    opt: &ChunkOpts,
    host: &H,
) -> Result<(), SiftError> {
    let pol = cc_policy_tier(opt.tier, opt.alg);
    let mut blob = Vec::new();
    encode_chunk(&mut blob, CcKind::Int, vals, None, &pol, host)?;
    put_u32_le(out, blob.len() as u32);
    put_u32_le(out, 0);
    out.extend_from_slice(&blob);
    pad8(out);
    Ok(())
}

fn pack_frame(out: &mut Vec<u8>, v: &[u32; TID_MINI], width: u8) {
    let w = usize::from(width);
    if w == 0 {
        return;
    }
    let start = out.len();
    out.resize(start + 16 * w, 0);
    let dst = &mut out[start..start + 16 * w];
    let mut acc = 0u64;
    let mut nbits = 0usize;
    let mut k = 0usize;
    for &x in v {
        acc |= u64::from(x) << nbits;
        nbits += w;
        while nbits >= 8 {
            dst[k] = acc as u8;
            k += 1;
            acc >>= 8;
            nbits -= 8;
        }
    }
}

fn unpack_frame(src: &[u8], width: u8, out: &mut [u32; TID_MINI]) {
    let w = usize::from(width);
    if w == 0 {
        out.fill(0);
        return;
    }
    let mask = if w >= 32 {
        u64::from(u32::MAX)
    } else {
        (1u64 << w) - 1
    };
    let mut acc = 0u64;
    let mut nbits = 0usize;
    let mut rest = src;
    for slot in out.iter_mut() {
        if nbits < w {
            let need = (w - nbits).div_ceil(8);
            for &b in &rest[..need] {
                acc |= u64::from(b) << nbits;
                nbits += 8;
            }
            rest = &rest[need..];
        }
        *slot = (acc & mask) as u32;
        acc >>= w;
        nbits -= w;
    }
}

fn frame_width(v: &[u32], cnt: usize) -> u8 {
    let mut hist = [0usize; 34];
    for &x in &v[..cnt] {
        hist[bits_for(u64::from(x)) as usize] += 1;
    }
    let mut best = 32usize;
    let mut best_cost = 16 * 32;
    let mut over = cnt;
    for (w, &h) in hist.iter().enumerate().take(33) {
        over -= h;
        let cost = 16 * w + TID_PATCH_BYTES * over;
        if over <= TID_PATCH_MAX && cost < best_cost {
            best = w;
            best_cost = cost;
        }
    }
    best as u8
}

fn put_seq_delta<H: Host>(
    out: &mut Vec<u8>,
    blk: &[u32],
    opt: &ChunkOpts,
    host: &H,
) -> Result<(), SiftError> {
    let mut v = Vec::with_capacity(blk.len());
    v.push(i64::from(blk[0]));
    v.extend(
        blk.windows(2)
            .map(|w| zigzag(i64::from(w[1]) - i64::from(w[0])) as i64),
    );
    cc_blob_put_ints(out, &v, opt, host)
}

fn put_blk_dict<H: Host>(
    out: &mut Vec<u8>,
    blk: &[u32],
    opt: &ChunkOpts,
    host: &H,
) -> Result<Option<u16>, SiftError> {
    let mut sorted = blk.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    if sorted.len() > TID_DICT_MAX {
        return Ok(None);
    }
    let dict: Vec<i64> = sorted.iter().map(|&b| i64::from(b)).collect();
    let idx: Vec<_> = (blk)
        .into_iter()
        .map(|&b| {
            let pos = sorted.partition_point(|&x| x < b);
            pos as i64
        })
        .collect();
    cc_blob_put_ints(out, &dict, opt, host)?;
    cc_blob_put_ints(out, &idx, opt, host)?;
    Ok(Some(sorted.len() as u16))
}

fn put_pfor_mini(out: &mut Vec<u8>, blk: &[u32]) -> u32 {
    let n = blk.len();
    let nmb = n.div_ceil(TID_MINI);
    let mut bases = Vec::with_capacity(nmb);
    let mut widths = Vec::with_capacity(nmb);
    let mut data = Vec::new();
    let mut patches = Vec::new();
    let mut npatches = 0u32;

    for (m, chunk) in blk.chunks(TID_MINI).enumerate() {
        let from = m * TID_MINI;
        let cnt = chunk.len();
        let lo = chunk.iter().copied().min().unwrap_or(0);
        let mut v = [0u32; TID_MINI];
        for (dst, &val) in v.iter_mut().zip(chunk) {
            *dst = val - lo;
        }
        let w = frame_width(&v, cnt);
        bases.push(lo);
        widths.push(w);
        for (i, (slot, &val)) in v[..cnt].iter_mut().zip(chunk).enumerate() {
            if bits_for(u64::from(*slot)) > u32::from(w) {
                put_u16_le(&mut patches, (from + i) as u16);
                put_u32_le(&mut patches, val);
                *slot = 0;
                npatches += 1;
            }
        }
        pack_frame(&mut data, &v, w);
    }
    for b in bases {
        put_u32_le(out, b);
    }
    out.extend_from_slice(&widths);
    pad8(out);
    out.extend_from_slice(&data);
    out.extend_from_slice(&patches);
    pad8(out);
    npatches
}

fn maybe_zstd_frames<H: Host>(buf: &mut Vec<u8>, host: &H) -> bool {
    if buf.len() < TID_ZSTD_MIN || !host_alg_available(host, CcAlg::Zstd) {
        return false;
    }
    let Some(comp) = host_compress(host, CcAlg::Zstd, buf) else {
        return false;
    };
    if (8 + rup8(comp.len())) as u64 * 12 > (buf.len() as u64) * 11 {
        return false;
    }
    let raw_len = buf.len() as u32;
    let comp_len = comp.len() as u32;
    buf.clear();
    put_u32_le(buf, raw_len);
    put_u32_le(buf, comp_len);
    buf.extend_from_slice(&comp);
    pad8(buf);
    true
}

fn put_linear<H: Host>(
    out: &mut Vec<u8>,
    blk: &[u32],
    offs: &[i64],
    opt: &ChunkOpts,
    host: &H,
) -> Result<u16, SiftError> {
    let mx = offs.iter().copied().max().unwrap_or(0);
    let stride = mx + 1;
    let slot: Vec<i64> = blk
        .iter()
        .zip(offs.iter())
        .map(|(&b, &o)| i64::from(b) * stride + o)
        .collect();
    cc_blob_put_ints(out, &slot, opt, host)?;
    Ok(mx as u16)
}

fn put_blk_bitmap<H: Host>(
    out: &mut Vec<u8>,
    blk: &[u32],
    opt: &ChunkOpts,
    host: &H,
) -> Result<Option<u16>, SiftError> {
    let n = blk.len();
    let lo = blk.iter().copied().min().unwrap_or(0);
    let hi = blk.iter().copied().max().unwrap_or(0);
    let span = u64::from(hi) - u64::from(lo) + 1;
    if span > 16 * (n as u64) + 64 || span > u64::from(TID_BITMAP_BITS) {
        return Ok(None);
    }
    let nw = (span as usize).div_ceil(64);
    let mut words = vec![0u64; nw];
    for &b in blk {
        let d = (b - lo) as usize;
        words[d / 64] |= 1u64 << (d % 64);
    }
    let mut before = vec![0u32; nw];
    let mut nd = 0u32;
    for w in 0..nw {
        before[w] = nd;
        nd += words[w].count_ones();
    }
    if span / 8 >= u64::from(nd) * 2 || nd > u32::from(u16::MAX) {
        return Ok(None);
    }
    let mut rank = Vec::with_capacity(n);
    for &b in blk {
        let d = (b - lo) as usize;
        let rem = d & 63;
        let mask = if rem == 0 { 0 } else { (1u64 << rem) - 1 };
        let r = before[d / 64] + (words[d / 64] & mask).count_ones();
        rank.push(i64::from(r));
    }
    let pol = cc_policy_tier(opt.tier, opt.alg);
    let mut bblob = Vec::new();
    encode_bits(&mut bblob, &words, span as u32, &pol, host)?;
    put_u32_le(out, lo);
    put_u32_le(out, span as u32);
    put_u32_le(out, bblob.len() as u32);
    put_u32_le(out, 0);
    out.extend_from_slice(&bblob);
    pad8(out);
    cc_blob_put_ints(out, &rank, opt, host)?;
    Ok(Some(nd as u16))
}

fn put_offsets<H: Host>(
    out: &mut Vec<u8>,
    blk: &[u32],
    offs: &[i64],
    opt: &ChunkOpts,
    host: &H,
) -> Result<u8, SiftError> {
    let miss: Vec<_> = (0..offs.len())
        .map(|i| zigzag(offs[i] - offset_guess(blk, offs, i)) as i64)
        .collect();
    let mut raw = Vec::new();
    let mut guessed = Vec::new();
    cc_blob_put_ints(&mut raw, offs, opt, host)?;
    cc_blob_put_ints(&mut guessed, &miss, opt, host)?;
    if guessed.len() < raw.len() {
        out.extend_from_slice(&guessed);
        Ok(TID_OFFS_GUESSED)
    } else {
        out.extend_from_slice(&raw);
        Ok(0)
    }
}

fn adjacent_blocks(blk: &[u32]) -> usize {
    let mut near = 0usize;
    for i in 1..blk.len() {
        if blk[i] == blk[i - 1] || blk[i] == blk[i - 1].wrapping_add(1) {
            near += 1;
        }
    }
    near
}

/// Encodes `_tid` values into a `SIFT_CENC_TID_BLOCK` chunk body (`sift_chunk_put_tids`).
pub fn encode_tids<H: Host>(
    out: &mut Vec<u8>,
    tids: &[u64],
    cref: &mut ChunkRef,
    opt: &ChunkOpts,
    host: &H,
) -> Result<(), SiftError> {
    let n = tids.len();
    let mut offs = Vec::with_capacity(n);
    let mut blk = Vec::with_capacity(n);
    for &t in tids {
        if (t >> 48) != 0 {
            return Err(SiftError::limit(
                format!("heap address {t} exceeds 48 bits"),
                "An address of a heap block has at most 32 bits and an offset 16.",
            ));
        }
        offs.push((t & 0xFFFF) as i64);
        blk.push((t >> 16) as u32);
    }
    let mut tail = Vec::new();
    let oflags = put_offsets(&mut tail, &blk, &offs, opt, host)?;

    let cold = opt.tier.is_cold();
    let mut bodies: [Vec<u8>; 5] = Default::default();
    let mut hdrs = [TidBlockHeader::default(); 5];
    let mut ok = [true; 5];
    let has_offsets = [true, true, true, false, true];

    for (k, h) in hdrs.iter_mut().enumerate() {
        h.mode = (k + 1) as u8;
        h.flags = oflags;
    }
    ok[3] = cold;
    ok[4] = cold;
    if opt.tier == CompressTier::HotL0 {
        let clustered = adjacent_blocks(&blk) * 10 >= n.saturating_sub(1) * 7;
        ok[0] = clustered;
        ok[1] = false;
        ok[2] = !clustered;
    }
    if ok[0] {
        put_seq_delta(&mut bodies[0], &blk, opt, host)?;
    }
    if ok[1] {
        match put_blk_dict(&mut bodies[1], &blk, opt, host)? {
            Some(nd) => hdrs[1].param0 = nd,
            None => ok[1] = false,
        }
    }
    if ok[2] {
        hdrs[2].param0 = TID_MINI as u16;
        hdrs[2].n_patches = put_pfor_mini(&mut bodies[2], &blk);
        if cold && maybe_zstd_frames(&mut bodies[2], host) {
            hdrs[2].flags |= TID_PFOR_ZSTD;
        }
    }
    if ok[3] {
        hdrs[3].param0 = put_linear(&mut bodies[3], &blk, &offs, opt, host)?;
        hdrs[3].flags &= !TID_OFFS_GUESSED;
    }
    if ok[4] {
        match put_blk_bitmap(&mut bodies[4], &blk, opt, host)? {
            Some(nd) => hdrs[4].param0 = nd,
            None => ok[4] = false,
        }
    }

    let mut pick: Option<(usize, usize)> = None;
    for k in 0..5 {
        if !ok[k] {
            continue;
        }
        let sz = bodies[k].len() + if has_offsets[k] { tail.len() } else { 0 };
        if pick.is_none_or(|(_, best)| sz < best) {
            pick = Some((k, sz));
        }
    }
    let idx = match pick {
        Some((k, _)) => k,
        None => {
            bodies[2].clear();
            hdrs[2].param0 = TID_MINI as u16;
            hdrs[2].n_patches = put_pfor_mini(&mut bodies[2], &blk);
            if cold && maybe_zstd_frames(&mut bodies[2], host) {
                hdrs[2].flags |= TID_PFOR_ZSTD;
            }
            2
        }
    };

    out.extend_from_slice(&hdrs[idx].to_bytes());
    out.extend_from_slice(&bodies[idx]);
    if has_offsets[idx] {
        out.extend_from_slice(&tail);
    }
    pad8(out);
    cref.enc = CENC_TID_BLOCK;
    cref.flags = CHUNK_ALL_VALID;
    cref.nnonnull = n as u32;
    Ok(())
}

fn get_ints_head<H: Host>(
    body: &[u8],
    pos: usize,
    nvals: u32,
    w: usize,
    out: &mut [i64],
    host: &H,
) -> Result<usize, SiftError> {
    let slice = body
        .get(pos..)
        .ok_or_else(|| corrupt("_tid chunk ends before its streams"))?;
    let blen = sift_abi::bytes::try_u32_at(slice, 0)
        .ok_or_else(|| corrupt("_tid codec blob truncated"))? as usize;
    let payload = slice
        .get(
            8..8usize
                .checked_add(blen)
                .ok_or_else(|| corrupt("_tid codec blob overflow"))?,
        )
        .ok_or_else(|| corrupt("_tid codec blob out of bounds"))?;
    let whole = 8usize
        .checked_add(rup8(blen))
        .filter(|&w| w <= slice.len())
        .ok_or_else(|| corrupt("_tid codec blob out of bounds"))?;
    let cc = CcChunk::open_rows(payload, false, nvals, host)?;
    if w < nvals as usize {
        cc.decode_head(w as u32, &mut out[..w])?;
    } else {
        cc.decode(&mut out[..nvals as usize])?;
    }
    Ok(pos + whole)
}

fn block_at(base: i64, delta: i64) -> Result<u32, SiftError> {
    let v = base
        .checked_add(delta)
        .ok_or_else(|| corrupt("_tid heap block overflow"))?;
    u32::try_from(v).map_err(|_| corrupt("_tid heap block past 32 bits"))
}

fn get_pfor_frames(
    body: &[u8],
    pos: usize,
    n: usize,
    w: usize,
    npatches: u32,
    blk: &mut [u32],
) -> Result<usize, SiftError> {
    let nmb = n.div_ceil(TID_MINI);
    let hdr_bytes = rup8(nmb * 5);
    let mut at = pos
        .checked_add(hdr_bytes)
        .ok_or_else(|| corrupt("_tid pfor header overflow"))?;
    if at > body.len() {
        return Err(corrupt("_tid pfor header does not fit chunk"));
    }
    let bases_off = pos;
    let widths_off = pos + nmb * 4;
    let mut data_bytes = 0usize;
    for m in 0..nmb {
        let width = body[widths_off + m];
        if width > 32 {
            return Err(corrupt(format!("_tid frame is {width} bits wide")));
        }
        data_bytes += 16 * usize::from(width);
    }
    let patch_bytes = (npatches as usize)
        .checked_mul(TID_PATCH_BYTES)
        .ok_or_else(|| corrupt("_tid patch size overflow"))?;
    if at
        .checked_add(data_bytes)
        .and_then(|x| x.checked_add(patch_bytes))
        .is_none_or(|end| end > body.len())
    {
        return Err(corrupt("_tid frames and patches do not fit chunk"));
    }
    let mut frame_vals = [0u32; TID_MINI];
    for m in 0..nmb {
        let width = body[widths_off + m];
        let base = read_u32_le(body, bases_off + m * 4)?;
        let from = m * TID_MINI;
        let cnt = TID_MINI.min(n - from);
        if from < w {
            unpack_frame(
                &body[at..at + 16 * usize::from(width)],
                width,
                &mut frame_vals,
            );
            for i in 0..cnt {
                blk[from + i] = base.wrapping_add(frame_vals[i]);
            }
        }
        at += 16 * usize::from(width);
    }
    for k in 0..(npatches as usize) {
        let row = usize::from(read_u16_le(body, at + k * TID_PATCH_BYTES)?);
        let b = read_u32_le(body, at + k * TID_PATCH_BYTES + 2)?;
        if row >= n {
            return Err(corrupt("_tid patch row out of bounds"));
        }
        blk[row] = b;
    }
    Ok(at + rup8(patch_bytes))
}

/// Decodes the first `w` TIDs of a `SIFT_CENC_TID_BLOCK` chunk body (`sift_chunk_tids_head`).
pub fn decode_tids_head<H: Host>(
    enc: u16,
    body: &[u8],
    n: usize,
    w: usize,
    out: &mut [u64],
    host: &H,
) -> Result<(), SiftError> {
    if w == 0 {
        return Ok(());
    }
    if w > n || out.len() < w {
        return Err(corrupt("_tid decode output buffer out of bounds"));
    }
    if enc != CENC_TID_BLOCK {
        return Err(SiftError::unsupported(
            format!("chunk encoding {enc} is not supported for _tid"),
            "The part was written by another release: REINDEX the index.",
        ));
    }
    let h = TidBlockHeader::from_bytes(body)?;
    let mut pos = TidBlockHeader::SIZE;
    let mut scratch = vec![0i64; w];
    if h.mode == TID_MODE_LINEAR {
        get_ints_head(body, pos, n as u32, w, &mut scratch, host)?;
        return linear_tids(&scratch, h.param0, out);
    }
    let mut blk = vec![0u32; n];

    match h.mode {
        TID_MODE_SEQ_DELTA => {
            pos = get_ints_head(body, pos, n as u32, w, &mut scratch, host)?;
            blk[0] = block_at(0, scratch[0])?;
            for i in 1..w {
                blk[i] = block_at(i64::from(blk[i - 1]), unzigzag(scratch[i] as u64))?;
            }
        }
        TID_MODE_BLK_DICT => {
            let nd = usize::from(h.param0);
            if nd == 0 || nd > TID_DICT_MAX {
                return Err(corrupt(format!("_tid chunk names {nd} distinct blocks")));
            }
            let mut dict = vec![0i64; nd];
            pos = get_ints_head(body, pos, nd as u32, nd, &mut dict, host)?;
            pos = get_ints_head(body, pos, n as u32, w, &mut scratch, host)?;
            for i in 0..w {
                let idx = usize::try_from(scratch[i])
                    .map_err(|_| corrupt("_tid block dict index negative"))?;
                if idx >= nd {
                    return Err(corrupt("_tid block dict index out of bounds"));
                }
                blk[i] = block_at(0, dict[idx])?;
            }
        }
        TID_MODE_PFOR_MINI => {
            if usize::from(h.param0) != TID_MINI {
                return Err(corrupt(format!(
                    "_tid chunk has frames of {} rows",
                    h.param0
                )));
            }
            if (h.flags & TID_PFOR_ZSTD) != 0 {
                if pos + 8 > body.len() {
                    return Err(corrupt("_tid zstd header truncated"));
                }
                let raw_len = read_u32_le(body, pos)? as usize;
                let comp_len = read_u32_le(body, pos + 4)? as usize;
                if raw_len > n * 9 + 4096 || pos + 8 + comp_len > body.len() {
                    return Err(corrupt("_tid compressed frames out of bounds"));
                }
                let mut raw = vec![0u8; raw_len];
                host_decompress(
                    host,
                    CcAlg::Zstd,
                    &body[pos + 8..pos + 8 + comp_len],
                    &mut raw,
                )?;
                let _ = get_pfor_frames(&raw, 0, n, w, h.n_patches, &mut blk)?;
                pos += 8 + rup8(comp_len);
            } else {
                pos = get_pfor_frames(body, pos, n, w, h.n_patches, &mut blk)?;
            }
        }
        TID_MODE_BLK_BITMAP => {
            let ndistinct = usize::from(h.param0);
            if pos + 16 > body.len() {
                return Err(corrupt("_tid bitmap header truncated"));
            }
            let lo = read_u32_le(body, pos)?;
            let nbits = read_u32_le(body, pos + 4)?;
            let blen = read_u32_le(body, pos + 8)? as usize;
            if nbits == 0
                || nbits > TID_BITMAP_BITS
                || u64::from(lo) + u64::from(nbits) > u64::from(u32::MAX) + 1
                || pos + 16 + rup8(blen) > body.len()
            {
                return Err(corrupt("_tid bitmap out of range"));
            }
            let mut words = vec![0u64; (nbits as usize).div_ceil(64)];
            decode_bits(&body[pos + 16..pos + 16 + blen], nbits, &mut words, host)?;
            let mut dict = Vec::with_capacity(ndistinct);
            for b in 0..nbits {
                if ((words[(b / 64) as usize] >> (b & 63)) & 1) != 0 {
                    if dict.len() == ndistinct {
                        return Err(corrupt("_tid bitmap has more blocks than declared"));
                    }
                    dict.push(lo + b);
                }
            }
            if dict.len() != ndistinct {
                return Err(corrupt("_tid bitmap has fewer blocks than declared"));
            }
            pos = get_ints_head(body, pos + 16 + rup8(blen), n as u32, w, &mut scratch, host)?;
            for i in 0..w {
                let r = usize::try_from(scratch[i])
                    .map_err(|_| corrupt("_tid bitmap rank negative"))?;
                if r >= dict.len() {
                    return Err(corrupt("_tid bitmap rank out of bounds"));
                }
                blk[i] = dict[r];
            }
        }
        other => {
            return Err(corrupt(format!("_tid chunk has unknown mode {other}")));
        }
    }

    let _ = get_ints_head(body, pos, n as u32, w, &mut scratch, host)?;
    for i in 0..w {
        let mut off = scratch[i];
        if (h.flags & TID_OFFS_GUESSED) != 0 {
            let prev = if i > 0 && blk[i] == blk[i - 1] {
                (out[i - 1] & 0xFFFF) as i64 + 1
            } else {
                1
            };
            off = prev
                .checked_add(unzigzag(off as u64))
                .ok_or_else(|| corrupt("_tid guessed offset overflow"))?;
        }
        out[i] = (u64::from(blk[i]) << 16) | ((off as u64) & 0xFFFF);
    }
    Ok(())
}

#[cold]
#[inline(never)]
fn linear_tids_err(slots: &[i64], limit: u64) -> SiftError {
    for &slot in slots {
        if (slot as u64) >= limit {
            return corrupt(if slot < 0 {
                "_tid linear slot negative"
            } else {
                "_tid linear block exceeds 32 bits"
            });
        }
    }
    corrupt("_tid linear block exceeds 32 bits")
}

fn linear_tids(slots: &[i64], max_offset: u16, out: &mut [u64]) -> Result<(), SiftError> {
    let stride = u64::from(max_offset) + 1;
    let limit = stride << 32;
    let n = slots.len().min(out.len());
    let slots = &slots[..n];
    let out = &mut out[..n];
    let mut or_acc = 0u64;
    if stride.is_power_of_two() {
        let shift = stride.trailing_zeros();
        let mask = stride - 1;
        for (&slot, dst) in slots.iter().zip(out) {
            let s = slot as u64;
            or_acc |= s;
            *dst = ((s >> shift) << 16) | (s & mask);
        }
    } else {
        let reciprocal = u128::from(u64::MAX / stride);
        let (in_q, in_r) = slots.as_chunks::<4>();
        let (out_q, out_r) = out.as_chunks_mut::<4>();
        for (src, dst) in in_q.iter().zip(out_q) {
            let (s0, s1, s2, s3) = (src[0] as u64, src[1] as u64, src[2] as u64, src[3] as u64);
            or_acc |= (s0 | s1) | (s2 | s3);
            // For slot + 1 <= 2^48, rounding the reciprocal down loses at most 2^-16,
            // at most one stride fraction. Exact multiples round into the preceding block.
            let b0 = ((u128::from(s0.wrapping_add(1)) * reciprocal) >> 64) as u64;
            let b1 = ((u128::from(s1.wrapping_add(1)) * reciprocal) >> 64) as u64;
            let b2 = ((u128::from(s2.wrapping_add(1)) * reciprocal) >> 64) as u64;
            let b3 = ((u128::from(s3.wrapping_add(1)) * reciprocal) >> 64) as u64;
            dst[0] = (b0 << 16) | s0.wrapping_sub(b0.wrapping_mul(stride));
            dst[1] = (b1 << 16) | s1.wrapping_sub(b1.wrapping_mul(stride));
            dst[2] = (b2 << 16) | s2.wrapping_sub(b2.wrapping_mul(stride));
            dst[3] = (b3 << 16) | s3.wrapping_sub(b3.wrapping_mul(stride));
        }
        for (&slot, dst) in in_r.iter().zip(out_r) {
            let s = slot as u64;
            or_acc |= s;
            let block = ((u128::from(s.wrapping_add(1)) * reciprocal) >> 64) as u64;
            *dst = (block << 16) | s.wrapping_sub(block.wrapping_mul(stride));
        }
    }
    if or_acc >= limit && slots.iter().any(|&slot| (slot as u64) >= limit) {
        return Err(linear_tids_err(slots, limit));
    }
    Ok(())
}
