//! `GRN2` granule record and chunk encoder mirroring `src/col/granule/enc.c`
//! and `src/col/granule/put.c`.

use sift_codec::{
    CcAlg, CcKind, CcTag, alprd_trailing_zeros, encode_alp_chunk, encode_alprd,
    encode_chunk as cc_encode_chunk, encode_float_bss, est_alp, est_alprd,
};
use sift_host::{Host, SiftError};
use sift_simd::bits::{bytes_to_bits, count_nonzero_u8};

use crate::enc_str::put_str_chunk;
use crate::framed::{frame_f8_put, frames_put};
use crate::tid::encode_tids;
use crate::{
    CENC_ALL_NULL, CENC_ALP, CENC_ALP_RD, CENC_BOOL_BITS, CENC_FLOAT_BSS, CENC_FLOAT_RAW,
    CENC_INT_CONST, CENC_INT_DELTA, CENC_INT_FOR, CENC_INTERVAL16, CENC_KEY_PRESENT, CENC_LIST_LEN,
    CENC_NUM64, CENC_NUM128, CENC_RLE, CENC_STR_INLINE, CENC_STR_VIEW, CENC_UUID16, CHUNK_ALL_NULL,
    CHUNK_ALL_VALID, CHUNK_COMPRESSED, CHUNK_ELEMS, CHUNK_GROUP_MAX, CHUNK_GROUP_SHIFT,
    CHUNK_HAS_KINDS, CHUNK_HAS_OVERFLOW, COL_TID_IDX, COLTAG_ARRAY, COLTAG_JNULL, COLTAG_NONE,
    COLTAG_OBJECT, ChunkOpts, ChunkRef, ColHint, ColIn, ColKind, CompressTier, ENC_FRAMED,
    ENC_KEY_ALL_ABSENT, ENC_KEY_ALL_PRESENT, ENC_KEY_EQ_VALID, ENC_KEY_HAS_MASK, ENC_MASK,
    ENC_NONNULL_SPARSE, ENC_NULL_SPARSE, EXC_KINDS_PACKED, EXC_MASK_MIN_ROWS, EXC_MASK_WORDS,
    EXC_MASKED, EXC_SPARSE_MAX, ExcEntry, ExcHeader, FRAME_ROWS, FRAMED_LARGE_MAX_PCT,
    FRAMED_LARGE_MIN_BYTES, GDESC_ALL_FROZEN, GDESC_HAS_NULLS, GRANULE_MAGIC, GRANULE_ROWS,
    GranuleDesc, GranuleHeader, GranuleIn, KeyPresentHdr, KeyPresentMode, NULL_SPARSE_MAX_DIV,
    cc_policy_tier, granule_crc32c, host_alg_available, host_compress, invalid, key_row_present,
    pad8, put_i64_le, put_u16_le, put_u32_le, resolve_wrap_alg,
};

const WRAP_MIN: usize = 512;
const WRAP_HOT_MIN: usize = 2048;

const F8_SAMPLE_WINS: usize = 4;
const F8_SAMPLE_WIN: usize = 32;
const F8_BSS_WIN: usize = 64;
const F8_BSS_FRAME: usize = 18;

/// Encodes `vals` as a `[u32 len, u32 0, 0xC5 blob]` and returns the matching `CENC_*` tag
/// (`sift_put_cc_ints`).
pub(crate) fn put_cc_ints<H: Host>(
    out: &mut Vec<u8>,
    vals: &[i64],
    opt: &ChunkOpts<'_>,
    host: &H,
) -> Result<u16, SiftError> {
    let pol = cc_policy_tier(opt.tier, opt.alg);
    let mut blob = Vec::new();
    let info = cc_encode_chunk(&mut blob, CcKind::Int, vals, None, &pol, host)?;
    put_u32_le(out, blob.len() as u32);
    put_u32_le(out, 0);
    out.extend_from_slice(&blob);
    pad8(out);
    let tag = if info.tag == CcTag::Wrap as u8 {
        info.inner
    } else {
        info.tag
    };
    Ok(if tag == CcTag::Const as u8 {
        CENC_INT_CONST
    } else if tag == CcTag::Delta as u8 {
        CENC_INT_DELTA
    } else if tag == CcTag::Rle as u8 {
        CENC_RLE
    } else {
        CENC_INT_FOR
    })
}

fn put_row_list(out: &mut Vec<u8>, isnull: &[bool], want_null: bool, cnt: u16) {
    put_u16_le(out, cnt);
    for (i, &nl) in isnull.iter().enumerate() {
        if nl == want_null {
            put_u16_le(out, i as u16);
        }
    }
    pad8(out);
}

fn put_flags_bitmap(out: &mut Vec<u8>, flags: &[u8], invert: bool, align8: bool) {
    let nbytes = flags.len().div_ceil(8);
    let start = out.len();
    out.resize(start + nbytes, 0);
    if !flags.is_empty() {
        bytes_to_bits(flags, invert, &mut out[start..start + nbytes]);
    }
    if align8 {
        pad8(out);
    }
}

fn put_validity(
    out: &mut Vec<u8>,
    isnull: Option<&[bool]>,
    n: usize,
    cref: &mut ChunkRef,
) -> usize {
    let nn = match isnull {
        None => n,
        Some(flags) => {
            let bytes: Vec<u8> = flags.iter().map(|&b| u8::from(b)).collect();
            n - (count_nonzero_u8(&bytes) as usize)
        }
    };
    cref.nnonnull = nn as u32;
    if nn == n {
        cref.flags |= CHUNK_ALL_VALID;
    } else if nn == 0 {
        cref.flags |= CHUNK_ALL_NULL;
    } else if let Some(flags) = isnull {
        if n - nn <= n / NULL_SPARSE_MAX_DIV {
            put_row_list(out, flags, true, (n - nn) as u16);
            cref.enc |= ENC_NULL_SPARSE;
        } else if nn <= n / NULL_SPARSE_MAX_DIV {
            put_row_list(out, flags, false, nn as u16);
            cref.enc |= ENC_NONNULL_SPARSE;
        } else {
            let bytes: Vec<u8> = flags.iter().map(|&b| u8::from(b)).collect();
            put_flags_bitmap(out, &bytes, true, true);
        }
    }
    nn
}

#[inline]
const fn exc_kind(tag: u8) -> u8 {
    if tag == COLTAG_OBJECT || tag == COLTAG_ARRAY || tag == COLTAG_NONE {
        2
    } else {
        1
    }
}

fn has_tags(col: &ColIn<'_>, n: usize) -> bool {
    col.tags.is_some_and(|t| t[..n].iter().any(|&v| v != 0))
}

fn put_exceptions<H: Host>(
    out: &mut Vec<u8>,
    col: &ColIn<'_>,
    n: usize,
    cref: &mut ChunkRef,
    opt: &ChunkOpts<'_>,
    host: &H,
) -> Result<(), SiftError> {
    let Some(tags) = col.tags else {
        return Ok(());
    };
    let mut h = ExcHeader::default();
    let mut pay = 0u64;
    for (r, &t) in tags.iter().enumerate().take(n) {
        if t != 0 {
            h.n_entries += 1;
            if t == COLTAG_JNULL || !col.is_null_at(r) {
                cref.flags |= CHUNK_HAS_KINDS;
            } else {
                cref.flags |= CHUNK_HAS_OVERFLOW;
            }
            pay += col.xpay_at(r).len() as u64;
        }
    }
    h.payload_bytes = u32::try_from(pay).map_err(|_| {
        SiftError::limit(
            format!("chunk exception payloads take {pay} bytes, past 4 GiB"),
            "Keep fewer or smaller values per row.",
        )
    })?;
    if h.n_entries > EXC_SPARSE_MAX && n >= EXC_MASK_MIN_ROWS {
        h.flags |= EXC_MASKED;
    }
    if pay == 0 {
        let kinds_i64: Vec<i64> = tags[..n].iter().map(|&t| i64::from(t)).collect();
        let mut kinds_buf = Vec::new();
        let _ = put_cc_ints(&mut kinds_buf, &kinds_i64, opt, host)?;
        if kinds_buf.len() < h.block_len() {
            h.flags = EXC_KINDS_PACKED;
            h.payload_bytes = kinds_buf.len() as u32;
            out.extend_from_slice(&h.to_bytes());
            out.extend_from_slice(&kinds_buf);
            pad8(out);
            return Ok(());
        }
    }
    out.extend_from_slice(&h.to_bytes());
    if (h.flags & EXC_MASKED) != 0 {
        let mut mask = [0u64; EXC_MASK_WORDS];
        for (r, &t) in tags[..n].iter().enumerate() {
            if t != 0 {
                mask[r >> 6] |= 1u64 << (r & 63);
            }
        }
        for w in mask {
            out.extend_from_slice(&w.to_le_bytes());
        }
    }
    let mut off = 0u32;
    for (r, &t) in tags[..n].iter().enumerate() {
        if t != 0 {
            let e = ExcEntry {
                row_idx: r as u16,
                kind: exc_kind(t),
                tag: t,
                payload_off: off,
            };
            out.extend_from_slice(&e.to_bytes());
            off += col.xpay_at(r).len() as u32;
        }
    }
    let sentinel = ExcEntry {
        row_idx: 0,
        kind: 0,
        tag: 0,
        payload_off: h.payload_bytes,
    };
    out.extend_from_slice(&sentinel.to_bytes());
    for (r, &t) in tags[..n].iter().enumerate() {
        if t != 0 {
            let xp = col.xpay_at(r);
            if !xp.is_empty() {
                out.extend_from_slice(xp);
            }
        }
    }
    pad8(out);
    Ok(())
}

fn put_key_present(out: &mut Vec<u8>, col: &ColIn<'_>, n: usize, cref: &mut ChunkRef) {
    let mut present = vec![0u8; n];
    let mut npresent = 0usize;
    let mut eq_valid = true;
    for (r, slot) in present.iter_mut().enumerate().take(n) {
        let valid = !col.is_null_at(r);
        let p = key_row_present(!valid, col.tag_at(r));
        *slot = u8::from(p);
        npresent += usize::from(p);
        eq_valid &= p == valid;
    }
    if npresent == 0 {
        cref.enc |= ENC_KEY_ALL_ABSENT;
    } else if npresent == n {
        cref.enc |= ENC_KEY_ALL_PRESENT;
    } else if eq_valid {
        cref.enc |= ENC_KEY_EQ_VALID;
    } else {
        let list_bytes = 2 * npresent;
        let neg_bytes = 2 * (n - npresent);
        let bitmap_bytes = n.div_ceil(8);
        cref.enc |= ENC_KEY_HAS_MASK;
        let hdr = if list_bytes <= neg_bytes && list_bytes <= bitmap_bytes {
            KeyPresentHdr {
                mode: KeyPresentMode::Array16 as u16,
                count: npresent as u16,
                npresent: npresent as u32,
            }
        } else if neg_bytes <= bitmap_bytes {
            KeyPresentHdr {
                mode: KeyPresentMode::NegArray16 as u16,
                count: (n - npresent) as u16,
                npresent: npresent as u32,
            }
        } else {
            KeyPresentHdr {
                mode: KeyPresentMode::Bitmap as u16,
                count: n as u16,
                npresent: npresent as u32,
            }
        };
        out.extend_from_slice(&hdr.to_bytes());
        if hdr.mode == KeyPresentMode::Bitmap as u16 {
            put_flags_bitmap(out, &present, false, false);
        } else {
            let want = hdr.mode == KeyPresentMode::Array16 as u16;
            for (r, &p) in present.iter().enumerate() {
                if (p != 0) == want {
                    put_u16_le(out, r as u16);
                }
            }
        }
        pad8(out);
    }
}

fn put_int_chunk<H: Host>(
    out: &mut Vec<u8>,
    col: &ColIn<'_>,
    n: usize,
    nn: usize,
    cref: &mut ChunkRef,
    opt: &ChunkOpts<'_>,
    host: &H,
) -> Result<(), SiftError> {
    let mut vals = Vec::with_capacity(nn);
    for r in 0..n {
        if !col.is_null_at(r) {
            vals.push(col.ints[r]);
        }
    }
    let mut min = vals[0];
    let mut max = vals[0];
    for &v in &vals[1..] {
        min = min.min(v);
        max = max.max(v);
    }
    if col.hint == ColHint::Num64 {
        put_i64_le(out, i64::from(col.scale));
        let _ = put_cc_ints(out, &vals, opt, host)?;
        cref.enc |= CENC_NUM64;
    } else if matches!(col.hint, ColHint::Bool | ColHint::DocPresent) && min != max {
        let flags: Vec<u8> = vals.iter().map(|&v| u8::from(v != 0)).collect();
        put_flags_bitmap(out, &flags, false, true);
        cref.enc |= CENC_BOOL_BITS;
    } else if col.hint == ColHint::List {
        let nb = n.div_ceil(64) + 1;
        let mut boff = vec![0u32; nb];
        let mut total = 0u32;
        let mut vi = 0usize;
        for r in 0..n {
            if r % 64 == 0 {
                boff[r / 64] = total;
            }
            if !col.is_null_at(r) {
                total = total.wrapping_add(vals[vi] as u32);
                vi += 1;
            }
        }
        boff[n.div_ceil(64)] = total;
        put_u32_le(out, n as u32);
        put_u32_le(out, total);
        for o in boff {
            put_u32_le(out, o);
        }
        pad8(out);
        let _ = put_cc_ints(out, &vals, opt, host)?;
        cref.enc |= CENC_LIST_LEN;
    } else if min == max {
        put_i64_le(out, min);
        cref.enc |= CENC_INT_CONST;
    } else if (opt.framed || opt.framed_large) && nn >= FRAME_ROWS * 2 {
        let mut plain = Vec::new();
        let enc = put_cc_ints(&mut plain, &vals, opt, host)?;
        if plain.len() >= FRAMED_LARGE_MIN_BYTES {
            let mut framed = Vec::new();
            frames_put(&mut framed, nn, |frame, first, cnt| {
                let _ = put_cc_ints(frame, &vals[first..first + cnt], opt, host)?;
                Ok(())
            })?;
            if opt.framed
                || (framed.len() as u64) * 100 <= (plain.len() as u64) * FRAMED_LARGE_MAX_PCT
            {
                out.extend_from_slice(&framed);
                cref.enc |= CENC_INT_FOR | ENC_FRAMED;
            } else {
                out.extend_from_slice(&plain);
                cref.enc |= enc;
            }
        } else {
            out.extend_from_slice(&plain);
            cref.enc |= enc;
        }
    } else {
        cref.enc |= put_cc_ints(out, &vals, opt, host)?;
    }
    Ok(())
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum F8Pick {
    Raw,
    Alp,
    AlpRd,
    Bss,
}

/// Chooses primary and fallback `f64` chunk encodings from estimated byte sizes.
pub fn choose_f8_picks(
    est_alp: u64,
    est_rd: u64,
    est_bss: u64,
    raw_cap: u64,
    has_walg: bool,
) -> (F8Pick, F8Pick) {
    let fam = est_alp.min(est_rd);
    let mut primary = if fam == u64::MAX && est_bss == u64::MAX {
        F8Pick::Raw
    } else if fam != u64::MAX && (est_bss == u64::MAX || fam <= est_bss + est_bss / 20) {
        if est_alp <= est_rd {
            F8Pick::Alp
        } else {
            F8Pick::AlpRd
        }
    } else {
        F8Pick::Bss
    };
    if fam.min(est_bss) >= raw_cap {
        primary = F8Pick::Raw;
    }
    let fallback = if has_walg && primary != F8Pick::Bss && primary != F8Pick::Raw {
        F8Pick::Bss
    } else {
        F8Pick::Raw
    };
    (primary, fallback)
}

fn f8_take_sample(vals: &[f64], win: usize) -> Vec<f64> {
    let cap = F8_SAMPLE_WINS * win;
    if vals.len() <= cap {
        return vals.to_vec();
    }
    let mut samp = Vec::with_capacity(cap);
    for w in 0..F8_SAMPLE_WINS {
        let off = ((vals.len() - win) as u64 * (w as u64) / ((F8_SAMPLE_WINS - 1) as u64)) as usize;
        samp.extend_from_slice(&vals[off..off + win]);
    }
    samp
}

fn f8_est_bss<H: Host>(vals: &[f64], alg: Option<CcAlg>, host: &H) -> u64 {
    let Some(a) = alg else {
        return u64::MAX;
    };
    if !host_alg_available(host, a) {
        return u64::MAX;
    }
    let samp = f8_take_sample(vals, F8_BSS_WIN);
    let sn = samp.len();
    let mut planes = Vec::with_capacity(sn * 8);
    encode_float_bss(&samp, &mut planes);
    match host_compress(host, a, &planes) {
        Some(comp) => {
            let zlen = comp.len();
            let payload = zlen.saturating_sub(F8_BSS_FRAME) as u64;
            payload * (vals.len() as u64) / (sn as u64) + (F8_BSS_FRAME as u64)
        }
        None => u64::MAX,
    }
}

#[allow(clippy::too_many_arguments)]
fn put_f8_pick<H: Host>(
    out: &mut Vec<u8>,
    pick: F8Pick,
    vals: &[f64],
    raw_cap: u64,
    cref: &mut ChunkRef,
    opt: &ChunkOpts<'_>,
    is_f4: bool,
    host: &H,
) -> Result<bool, SiftError> {
    match pick {
        F8Pick::Alp => {
            let pol = cc_policy_tier(opt.tier, opt.alg);
            let mut tmp = Vec::new();
            encode_alp_chunk(&mut tmp, vals, is_f4, &pol, host)?;
            if (tmp.len() as u64) >= raw_cap {
                return Ok(false);
            }
            out.extend_from_slice(&tmp);
            cref.enc |= CENC_ALP;
            Ok(true)
        }
        F8Pick::AlpRd => {
            if !encode_alprd(out, vals, raw_cap)? {
                return Ok(false);
            }
            cref.enc |= CENC_ALP_RD;
            Ok(true)
        }
        F8Pick::Bss => {
            let alg = resolve_wrap_alg(opt, host);
            if opt.framed {
                frames_put(out, vals.len(), |frame, first, cnt| {
                    frame_f8_put(frame, &vals[first..first + cnt], alg, host);
                    Ok(())
                })?;
                cref.enc |= CENC_FLOAT_BSS | ENC_FRAMED;
                return Ok(true);
            }
            encode_float_bss(vals, out);
            cref.enc |= CENC_FLOAT_BSS;
            Ok(true)
        }
        F8Pick::Raw => {
            for &v in vals {
                out.extend_from_slice(&v.to_le_bytes());
            }
            cref.enc |= CENC_FLOAT_RAW;
            Ok(true)
        }
    }
}

fn put_f8_chunk<H: Host>(
    out: &mut Vec<u8>,
    col: &ColIn<'_>,
    n: usize,
    nn: usize,
    cref: &mut ChunkRef,
    opt: &ChunkOpts<'_>,
    host: &H,
) -> Result<(), SiftError> {
    let mut vals = Vec::with_capacity(nn);
    for r in 0..n {
        if !col.is_null_at(r) {
            vals.push(col.floats[r]);
        }
    }
    let is_f4 = col.hint == ColHint::F4;
    let raw_cap = (nn as u64) * 8 * 95 / 100;
    let (primary, fallback) = if nn >= 8 {
        let tz = alprd_trailing_zeros(&vals);
        let samp = f8_take_sample(&vals, F8_SAMPLE_WIN);
        let walg = if opt.tier.is_cold() {
            resolve_wrap_alg(opt, host)
        } else {
            None
        };
        let e_alp = est_alp(&samp, nn as u32, is_f4);
        let e_rd = est_alprd(&samp, nn as u32, tz);
        let e_bss = f8_est_bss(&vals, walg, host);
        choose_f8_picks(e_alp, e_rd, e_bss, raw_cap, walg.is_some())
    } else {
        (F8Pick::Raw, F8Pick::Raw)
    };
    if !put_f8_pick(out, primary, &vals, raw_cap, cref, opt, is_f4, host)? {
        let _ = put_f8_pick(out, fallback, &vals, raw_cap, cref, opt, is_f4, host)?;
    }
    Ok(())
}

#[inline]
const fn wrappable(enc: u16) -> bool {
    if (enc & ENC_FRAMED) != 0 {
        return false;
    }
    matches!(
        enc & ENC_MASK,
        CENC_STR_INLINE
            | CENC_STR_VIEW
            | CENC_FLOAT_BSS
            | CENC_FLOAT_RAW
            | CENC_UUID16
            | CENC_NUM128
            | CENC_INTERVAL16
            | CENC_BOOL_BITS
    )
}

fn wrap_chunk<H: Host>(
    body: &mut Vec<u8>,
    alg: Option<CcAlg>,
    cref: &mut ChunkRef,
    probe: bool,
    deep: bool,
    host: &H,
) {
    let Some(a) = alg else {
        return;
    };
    let min_len = if probe { WRAP_HOT_MIN } else { WRAP_MIN };
    if body.len() < min_len || !host_alg_available(host, a) {
        return;
    }
    if probe {
        let head_ok = host_compress(host, a, &body[..512]).is_some_and(|c| c.len() <= 512 - 128);
        if !head_ok {
            let tail_ok = host_compress(host, a, &body[body.len() - 512..])
                .is_some_and(|c| c.len() <= 512 - 128);
            if !tail_ok {
                return;
            }
        }
    }
    let Some(comp) = host_compress(host, a, body) else {
        return;
    };
    let raw_len = body.len();
    let gain = if deep { raw_len * 2 / 25 } else { raw_len / 8 };
    if 8 + comp.len() <= raw_len.saturating_sub(gain) {
        body.clear();
        put_u32_le(body, u32::from(a as u8));
        put_u32_le(body, raw_len as u32);
        body.extend_from_slice(&comp);
        cref.flags |= CHUNK_COMPRESSED;
    }
}

/// Encodes one column chunk into `out` and populates `cref` (`sift_chunk_put`).
pub(crate) fn encode_chunk<H: Host>(
    out: &mut Vec<u8>,
    col: &ColIn<'_>,
    n: usize,
    cref: &mut ChunkRef,
    opt: &ChunkOpts<'_>,
    host: &H,
) -> Result<(), SiftError> {
    if n > GRANULE_ROWS {
        return Err(invalid(format!(
            "chunk holds {n} values, past the {GRANULE_ROWS} limit"
        )));
    }
    let mut body = Vec::new();
    let nn = put_validity(&mut body, col.isnull, n, cref);
    if has_tags(col, n) {
        put_exceptions(&mut body, col, n, cref, opt, host)?;
    }
    if col.key_leaf || col.hint == ColHint::KeyPresent {
        put_key_present(&mut body, col, n, cref);
    }
    if nn == 0 {
        cref.enc |= CENC_ALL_NULL;
    } else if col.hint == ColHint::KeyPresent {
        cref.enc |= CENC_KEY_PRESENT;
    } else {
        match col.kind {
            ColKind::Int => put_int_chunk(&mut body, col, n, nn, cref, opt, host)?,
            ColKind::F8 => put_f8_chunk(&mut body, col, n, nn, cref, opt, host)?,
            ColKind::Str => put_str_chunk(&mut body, col, n, nn, cref, opt, host)?,
        }
    }
    if wrappable(cref.enc) && !(col.hint == ColHint::Uuid && opt.tier.is_cold()) {
        wrap_chunk(
            &mut body,
            resolve_wrap_alg(opt, host),
            cref,
            !opt.tier.is_cold(),
            opt.tier == CompressTier::ColdL2,
            host,
        );
    }
    out.extend_from_slice(&body);
    Ok(())
}

fn chunk_rows(inp: &GranuleIn<'_>, col: &ColIn<'_>) -> Result<usize, SiftError> {
    if col.group1 == 0 {
        return Ok(inp.nrows);
    }
    let gidx = usize::from(col.group1 - 1);
    if gidx > usize::from(CHUNK_GROUP_MAX) || gidx >= inp.cols.len() {
        return Err(SiftError::limit(
            format!("element group column {gidx} out of range"),
            "Keep fewer array groups in the granule.",
        ));
    }
    let eoff = inp.cols[gidx].eoff.ok_or_else(|| {
        invalid(format!(
            "array group column {gidx} is missing element offsets"
        ))
    })?;
    if eoff.len() <= inp.nrows {
        return Err(invalid("array element offsets shorter than nrows + 1"));
    }
    Ok((eoff[inp.nrows] - eoff[0]) as usize)
}

/// Assembles pre-encoded chunk bodies into a `GRN2` granule record appended to `out`
/// (`sift_granule_assemble`).
pub(crate) fn assemble_granule(
    out: &mut Vec<u8>,
    inp: &GranuleIn<'_>,
    bodies: &[Vec<u8>],
    refs: &[ChunkRef],
) -> Result<GranuleDesc, SiftError> {
    let nchunks = inp.cols.len() + 1;
    if bodies.len() != nchunks || refs.len() != nchunks {
        return Err(invalid("chunk bodies/refs count mismatch"));
    }
    pad8(out);
    let start = out.len();
    let hdrlen = GranuleHeader::table_len(nchunks as u16);
    out.resize(start + hdrlen, 0);

    let mut has_nulls = false;
    let mut final_refs = Vec::with_capacity(nchunks);
    for c in 0..nchunks {
        let mut r = refs[c];
        let rel_off = out.len() - start;
        r.off = u32::try_from(rel_off).map_err(|_| {
            SiftError::limit(
                "granule record exceeds 4 GiB",
                "Keep fewer or smaller values per row.",
            )
        })?;
        r.len = u32::try_from(bodies[c].len()).map_err(|_| {
            SiftError::limit(
                "chunk exceeds 4 GiB",
                "Keep fewer or smaller values per row.",
            )
        })?;
        if (r.flags & CHUNK_ELEMS) == 0 && r.nnonnull != inp.nrows as u32 {
            has_nulls = true;
        }
        out.extend_from_slice(&bodies[c]);
        pad8(out);
        final_refs.push(r);
    }

    let hdr = GranuleHeader {
        magic: GRANULE_MAGIC,
        nrows: inp.nrows as u16,
        nchunks: nchunks as u16,
        flags: 0,
        pad: 0,
    };
    out[start..start + 16].copy_from_slice(&hdr.to_bytes());
    for (c, r) in final_refs.iter().enumerate() {
        let off = start + 16 + c * 16;
        out[off..off + 16].copy_from_slice(&r.to_bytes());
    }
    let crc = granule_crc32c(&out[start..start + hdrlen]);
    let data_len = u32::try_from(out.len() - start).map_err(|_| {
        SiftError::limit(
            "granule record exceeds 4 GiB",
            "Keep fewer or smaller values per row.",
        )
    })?;
    let mut tid_min = inp.tids[0];
    let mut tid_max = inp.tids[0];
    for &t in &inp.tids[1..inp.nrows] {
        tid_min = tid_min.min(t);
        tid_max = tid_max.max(t);
    }
    Ok(GranuleDesc {
        data_off: start as u64,
        data_len,
        nrows: inp.nrows as u16,
        flags: (if inp.all_frozen { GDESC_ALL_FROZEN } else { 0 })
            | (if has_nulls { GDESC_HAS_NULLS } else { 0 }),
        crc32c: crc,
        single_cmin: 0,
        min_xid: inp.min_xid,
        max_xid: inp.max_xid,
        tid_min,
        tid_max,
        row_base: inp.row_base,
    })
}

/// Encodes an entire `GRN2` granule record into `out` and returns its 64-byte
/// [`GranuleDesc`] (`sift_granule_encode`).
pub fn encode_granule<H: Host>(
    out: &mut Vec<u8>,
    inp: &GranuleIn<'_>,
    host: &H,
) -> Result<GranuleDesc, SiftError> {
    if inp.nrows == 0 || inp.nrows > GRANULE_ROWS {
        return Err(invalid(format!(
            "granule holds 1 to {GRANULE_ROWS} rows, not {}",
            inp.nrows
        )));
    }
    if inp.tids.len() < inp.nrows {
        return Err(invalid("tids slice shorter than nrows"));
    }
    let nchunks = inp.cols.len() + 1;
    let mut bodies = Vec::with_capacity(nchunks);
    let mut refs = Vec::with_capacity(nchunks);

    for c in 0..nchunks {
        let mut body = Vec::new();
        let mut cref = ChunkRef::default();
        let mut opt = ChunkOpts {
            tier: inp.tier,
            alg: inp.compress_alg,
            dict: None,
            fsst: None,
            framed: inp.framed,
            framed_large: inp.framed_large,
        };
        if c == COL_TID_IDX {
            encode_tids(&mut body, &inp.tids[..inp.nrows], &mut cref, &opt, host)?;
        } else {
            let ci = c - 1;
            let col = &inp.cols[ci];
            if let Some(dicts) = inp.dicts {
                opt.dict = dicts.get(ci).copied().flatten();
            }
            if let Some(fssts) = inp.part_fsst {
                opt.fsst = fssts.get(ci).copied().flatten();
            }
            let n = chunk_rows(inp, col)?;
            encode_chunk(&mut body, col, n, &mut cref, &opt, host)?;
            if col.group1 > 0 {
                cref.flags |= CHUNK_ELEMS | ((col.group1 - 1) << CHUNK_GROUP_SHIFT);
            }
        }
        bodies.push(body);
        refs.push(cref);
    }
    assemble_granule(out, inp, &bodies, &refs)
}
