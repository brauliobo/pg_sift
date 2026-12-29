//! Columnar float8 vector sub-codecs (`F8_OMIT..F8_SCALED_I64`) for PAG2 v8/v9 SoA blocks.

use crate::soa::codec::{
    SIFT_SOA_CODEC_CONST, SIFT_SOA_CODEC_OMIT, SIFT_SOA_F8_CONST, SIFT_SOA_F8_INT64,
    SIFT_SOA_F8_OMIT, SIFT_SOA_F8_RAW, SIFT_SOA_F8_SCALE_SHIFTS, SIFT_SOA_F8_SCALED_I64,
    SIFT_SOA_FMEAS_ALL_NON_SING, SIFT_SOA_FMEAS_ALL_PRESENT, SIFT_SOA_FMEAS_HAS_EXTREMA,
    SIFT_SOA_FMEAS_HAS_SUM_LO, SIFT_SOA_FMEAS_MIN_IS_MAX, SIFT_SOA_FMEAS_VALID_MASK,
    SIFT_SOA_MEAS_CNT_ALIAS_ROWS, SIFT_SOA_MEAS_FLOAT_SOA, SIFT_SOA_MEAS_HAS_SPECIAL,
    SIFT_SOA_MEAS_IS_FLOAT, SIFT_SOA_MEAS_SPLIT_EXTREMA, decode_u64_sparse, get_bitmap_counted,
    get_meas_head_scratch, get_sub_vec, load_le_u64, load_le_u64_partial, put_bitmap,
    put_meas_head, put_sub_vec, skip_sub_vec,
};
use crate::wire::{
    PreaggMeasure, SIFT_PM_COUNT_MASK, SIFT_PM_COUNT_SHIFT_MAX, SIFT_PM_COUNT_SHIFT_MIN,
    SIFT_PM_EXTREMA_MASK, SIFT_PM_HAS_NAN, SIFT_PM_HAS_NINF, SIFT_PM_HAS_NONNAN, SIFT_PM_HAS_PINF,
    Span, unzigzag,
};

/// Counts set bits in an `n`-bit packed bitmap without expanding it to byte flags.
pub(crate) fn count_bitmap_skip(sp: &mut Span<'_>, n: usize) -> Option<usize> {
    let src = sp.take(n.div_ceil(8))?;
    let (full, rem_bits) = (n >> 6, n & 63);
    let mut np = (0..full).map(|w| load_le_u64(src, w * 8).count_ones() as usize).sum::<usize>();
    if rem_bits > 0 {
        np += (load_le_u64_partial(&src[full * 8..]) & ((1u64 << rem_bits) - 1)).count_ones()
            as usize;
    }
    Some(np)
}

/// Counts set bits in an `n`-bit packed bitmap and records `(si, rank)` for every
/// selected index `sel[si]` whose bit is set, without expanding `n` byte flags.
pub(crate) fn bitmap_count_and_select_ranks(
    sp: &mut Span<'_>,
    n: usize,
    sel: &[u32],
    out_si: &mut Vec<u32>,
    out_p: &mut Vec<u32>,
) -> Option<usize> {
    let src = sp.take(n.div_ceil(8))?;
    out_si.clear();
    out_p.clear();
    if n == 0 { return Some(0); }
    out_si.reserve(sel.len());
    out_p.reserve(sel.len());
    let (full, rem_bits, mut np, mut si, sel_len) = (n >> 6, n & 63, 0u32, 0usize, sel.len());
    for w_idx in 0..full + usize::from(rem_bits > 0) {
        let w = if w_idx < full { load_le_u64(src, w_idx * 8) } else {
            load_le_u64_partial(&src[full * 8..]) & ((1u64 << rem_bits) - 1)
        };
        let word_end = ((w_idx + 1) << 6).min(n);
        if w == 0 {
            while si < sel_len && (sel[si] as usize) < word_end { si += 1; }
            continue;
        }
        if si >= sel_len || (sel[si] as usize) >= word_end {
            np += if w == u64::MAX { 64 } else { w.count_ones() };
            continue;
        }
        if w == u64::MAX {
            while si < sel_len && (sel[si] as usize) < word_end {
                out_si.push(si as u32);
                out_p.push(np + ((sel[si] as u32) & 63));
                si += 1;
            }
            np += 64;
            continue;
        }
        let (mut prev, mut rank, mut rem) = (0usize, np, w);
        while si < sel_len && (sel[si] as usize) < word_end {
            let local = (sel[si] as usize) & 63;
            let delta = local - prev;
            if delta == 1 {
                rank += (rem & 1) as u32;
                rem >>= 1;
            } else if delta > 1 {
                let mask = (1u64 << delta) - 1;
                let chunk = rem & mask;
                rank += if chunk == 0 { 0 } else if chunk == mask { delta as u32 } else { chunk.count_ones() };
                rem >>= delta;
            }
            prev = local;
            if (rem & 1) != 0 { out_si.push(si as u32); out_p.push(rank); }
            si += 1;
        }
        np = rank + if rem == 0 { 0 } else { rem.count_ones() };
    }
    Some(np as usize)
}

/// If the next sub-vector is `OMIT` or `CONST`, consumes it and returns `Some(Some(val))`.
/// If another codec, leaves `sp` untouched and returns `Some(None)`. Returns `None` if corrupt.
pub(crate) fn peek_sub_vec_const(sp: &mut Span<'_>, is_signed: bool) -> Option<Option<u64>> {
    let &codec = sp.rest().first()?;
    if codec == SIFT_SOA_CODEC_OMIT {
        sp.take(1)?;
        return Some(Some(0));
    }
    if codec != SIFT_SOA_CODEC_CONST { return Some(None); }
    sp.take(1)?;
    let len = sp.read_varint32()? as usize;
    let mut sub = Span::new(sp.take(len)?);
    let v = sub.read_varint()?;
    sub.is_empty().then_some(Some(if is_signed { unzigzag(v) as u64 } else { v }))
}

pub(crate) fn get_sub_vec_sparse(sp: &mut Span<'_>, n: usize, is_signed: bool, sel: &[u32], out: &mut [u64]) -> bool {
    let Some(codec) = sp.read_u8() else { return false };
    if codec == SIFT_SOA_CODEC_OMIT {
        if out.len() < sel.len() { return false; }
        out[..sel.len()].fill(0);
        return true;
    }
    let Some(data) = sp.read_varint32().and_then(|len| sp.take(len as usize)) else { return false };
    decode_u64_sparse(codec, data, n, is_signed, sel, out)
}

const F8_INV_POW2: [f64; 11] = [
    1.0, 0.5, 0.25, 0.125, 0.0625, 0.03125, 0.015625, 0.0078125, 0.00390625, 0.001953125,
    0.0009765625,
];

#[inline(always)]
fn ensure_len<T: Clone + Default>(v: &mut Vec<T>, n: usize) {
    if v.len() < n { v.resize(n, T::default()); }
}

/// Reusable scratch buffers for zero-allocation columnar float decoding across SoA blocks.
#[derive(Default)]
pub(crate) struct FloatDecodeScratch {
    pub(crate) iv: Vec<u64>,
    pub(crate) cnt: Vec<u64>,
    pub(crate) flg: Vec<u64>,
    pub(crate) present: Vec<u8>,
    pub(crate) lo_bm: Vec<u8>,
    pub(crate) ns_bm: Vec<u8>,
    pub(crate) sum_hi: Vec<f64>,
    pub(crate) lo_vals: Vec<f64>,
    pub(crate) mins: Vec<f64>,
    pub(crate) maxs: Vec<f64>,
    pub(crate) sel_si: Vec<u32>,
    pub(crate) sel_p: Vec<u32>,
    pub(crate) lo_si: Vec<u32>,
    pub(crate) lo_p: Vec<u32>,
    pub(crate) ns_si: Vec<u32>,
    pub(crate) ns_p: Vec<u32>,
}

#[inline]
fn ldexp_pow2(v: f64, shift: i32) -> f64 {
    if shift == 0 {
        v
    } else {
        v * 2.0_f64.powi(shift)
    }
}

fn f8_is_exact_scaled_i64(d: f64, shift: i32) -> Option<i64> {
    if !d.is_finite() {
        return None;
    }
    let scaled = ldexp_pow2(d, shift);
    if !scaled.is_finite()
        || !(-4_503_599_627_370_496.0..=4_503_599_627_370_496.0).contains(&scaled)
    {
        return None;
    }
    let iv = scaled as i64;
    let back = ldexp_pow2(iv as f64, -shift);
    (d.to_bits() == back.to_bits()).then_some(iv)
}

fn f8_needed_shift(d: f64, shift: i32) -> i32 {
    let max_s = i32::from(SIFT_SOA_F8_SCALE_SHIFTS);
    if !d.is_finite() {
        return max_s + 1;
    }
    let bits = d.to_bits();
    if bits == 0 {
        return shift;
    }
    if bits == (1u64 << 63) {
        return max_s + 1;
    }
    let exp = ((bits >> 52) & 0x7FF) as i32 - 1023;
    let mant = bits & ((1u64 << 52) - 1);
    let tz = if mant == 0 {
        52
    } else {
        mant.trailing_zeros() as i32
    };
    let need = (52 - tz - exp).max(shift);
    if need > max_s || f8_is_exact_scaled_i64(d, need).is_none() {
        max_s + 1
    } else {
        need
    }
}

fn pack_f8_vec(vals: &[f64], out: &mut Vec<u8>) {
    let pos_zero_bits = 0.0_f64.to_bits();
    let mut all_zero = true;
    let mut all_const = true;
    let mut shift = 0i32;
    for (i, &v) in vals.iter().enumerate() {
        if all_zero && v.to_bits() != pos_zero_bits {
            all_zero = false;
        }
        if all_const && i > 0 && v.to_bits() != vals[0].to_bits() {
            all_const = false;
        }
        if shift <= i32::from(SIFT_SOA_F8_SCALE_SHIFTS) {
            shift = f8_needed_shift(v, shift);
        }
    }
    if all_zero {
        out.push(SIFT_SOA_F8_OMIT);
        return;
    }
    if all_const {
        out.push(SIFT_SOA_F8_CONST);
        out.extend_from_slice(&vals[0].to_bits().to_le_bytes());
        return;
    }
    if shift <= i32::from(SIFT_SOA_F8_SCALE_SHIFTS) {
        let mut iv = Vec::with_capacity(vals.len());
        let mut ok = true;
        for &v in vals {
            match f8_is_exact_scaled_i64(v, shift) {
                Some(x) => iv.push(x as u64),
                None => {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            if shift == 0 {
                out.push(SIFT_SOA_F8_INT64);
            } else {
                out.push(SIFT_SOA_F8_SCALED_I64);
                out.push(shift as u8);
            }
            put_sub_vec(out, &iv, true, true);
            return;
        }
    }
    out.push(SIFT_SOA_F8_RAW);
    for &v in vals {
        out.extend_from_slice(&v.to_bits().to_le_bytes());
    }
}

#[derive(Copy, Clone)]
enum F8Decoded<'a> {
    Const(f64),
    Slice(&'a [f64]),
}

impl F8Decoded<'_> {
    #[inline(always)]
    fn get(&self, i: usize) -> f64 {
        match *self {
            F8Decoded::Const(v) => v,
            F8Decoded::Slice(s) => s[i],
        }
    }
}

#[inline(always)]
fn convert_i64_to_f64(src: &[u64], shift: usize, out: &mut [f64]) {
    if shift == 0 {
        let (sc, sr) = src.as_chunks::<4>();
        let (oc, or) = out.as_chunks_mut::<4>();
        for (o, c) in oc.iter_mut().zip(sc) {
            o[0] = (c[0] as i64) as f64;
            o[1] = (c[1] as i64) as f64;
            o[2] = (c[2] as i64) as f64;
            o[3] = (c[3] as i64) as f64;
        }
        for (o, &v) in or.iter_mut().zip(sr) {
            *o = (v as i64) as f64;
        }
    } else {
        let scale = F8_INV_POW2[shift];
        let (sc, sr) = src.as_chunks::<4>();
        let (oc, or) = out.as_chunks_mut::<4>();
        for (o, c) in oc.iter_mut().zip(sc) {
            o[0] = ((c[0] as i64) as f64) * scale;
            o[1] = ((c[1] as i64) as f64) * scale;
            o[2] = ((c[2] as i64) as f64) * scale;
            o[3] = ((c[3] as i64) as f64) * scale;
        }
        for (o, &v) in or.iter_mut().zip(sr) {
            *o = ((v as i64) as f64) * scale;
        }
    }
}

fn unpack_f8_vec_opt<'a>(
    sp: &mut Span<'_>,
    n: usize,
    buf: &'a mut Vec<f64>,
    iv: &mut Vec<u64>,
) -> Option<F8Decoded<'a>> {
    let tag = sp.read_u8()?;
    match tag {
        SIFT_SOA_F8_OMIT => Some(F8Decoded::Const(0.0)),
        SIFT_SOA_F8_CONST => Some(F8Decoded::Const(sp.read_f64_le()?)),
        SIFT_SOA_F8_INT64 | SIFT_SOA_F8_SCALED_I64 => {
            let shift = if tag == SIFT_SOA_F8_SCALED_I64 {
                let s = sp.read_u8()?;
                if s == 0 || s > SIFT_SOA_F8_SCALE_SHIFTS {
                    return None;
                }
                usize::from(s)
            } else {
                0
            };
            ensure_len(iv, n);
            if !get_sub_vec(sp, n, true, &mut iv[..n]) {
                return None;
            }
            ensure_len(buf, n);
            convert_i64_to_f64(&iv[..n], shift, &mut buf[..n]);
            Some(F8Decoded::Slice(&buf[..n]))
        }
        SIFT_SOA_F8_RAW => {
            let raw = sp.take(n * 8)?;
            ensure_len(buf, n);
            let out = &mut buf[..n];
            let (rc, rr) = raw.as_chunks::<32>();
            let (oc, or) = out.as_chunks_mut::<4>();
            for (o, c) in oc.iter_mut().zip(rc) {
                o[0] = f64::from_bits(u64::from_le_bytes(c[0..8].try_into().unwrap()));
                o[1] = f64::from_bits(u64::from_le_bytes(c[8..16].try_into().unwrap()));
                o[2] = f64::from_bits(u64::from_le_bytes(c[16..24].try_into().unwrap()));
                o[3] = f64::from_bits(u64::from_le_bytes(c[24..32].try_into().unwrap()));
            }
            for (slot, c) in or.iter_mut().zip(rr.chunks_exact(8)) {
                *slot = f64::from_bits(u64::from_le_bytes(c[..8].try_into().unwrap()));
            }
            Some(F8Decoded::Slice(&buf[..n]))
        }
        _ => None,
    }
}

fn unpack_f8_vec_sparse<'a>(
    sp: &mut Span<'_>,
    n: usize,
    sel: &[u32],
    buf: &'a mut Vec<f64>,
    iv: &mut Vec<u64>,
) -> Option<F8Decoded<'a>> {
    let tag = sp.read_u8()?;
    match tag {
        SIFT_SOA_F8_OMIT => Some(F8Decoded::Const(0.0)),
        SIFT_SOA_F8_CONST => Some(F8Decoded::Const(sp.read_f64_le()?)),
        SIFT_SOA_F8_INT64 | SIFT_SOA_F8_SCALED_I64 => {
            let shift = if tag == SIFT_SOA_F8_SCALED_I64 {
                let s = sp.read_u8()?;
                if s == 0 || s > SIFT_SOA_F8_SCALE_SHIFTS {
                    return None;
                }
                usize::from(s)
            } else {
                0
            };
            let k = sel.len();
            ensure_len(iv, k);
            if !get_sub_vec_sparse(sp, n, true, sel, &mut iv[..k]) {
                return None;
            }
            ensure_len(buf, k);
            convert_i64_to_f64(&iv[..k], shift, &mut buf[..k]);
            Some(F8Decoded::Slice(&buf[..k]))
        }
        SIFT_SOA_F8_RAW => {
            let raw = sp.take(n * 8)?;
            let k = sel.len();
            ensure_len(buf, k);
            for (slot, &idx) in buf[..k].iter_mut().zip(sel) {
                let p = idx as usize * 8;
                *slot = f64::from_bits(u64::from_le_bytes(raw[p..p + 8].try_into().unwrap()));
            }
            Some(F8Decoded::Slice(&buf[..k]))
        }
        _ => None,
    }
}

#[inline]
fn float_meas_is_present(pm: &PreaggMeasure) -> bool {
    pm.count_nonnull > 0
        || (pm.flags & (SIFT_PM_HAS_NAN | SIFT_PM_HAS_PINF | SIFT_PM_HAS_NINF | SIFT_PM_HAS_NONNAN))
            != 0
}

/// Packs a columnar float measure stream (`sift_soa_pack_float_meas`).
pub fn pack_float_meas(pms: &[PreaggMeasure], rows: Option<&[u64]>, out: &mut Vec<u8>) {
    let n = pms.len();
    let cnt: Vec<u64> = pms.iter().map(|p| p.count_nonnull).collect();
    let flg: Vec<u64> = pms.iter().map(|p| u64::from(p.flags)).collect();
    let any_special = pms.iter().any(|p| p.scale_or_special != 0);
    let mflags = SIFT_SOA_MEAS_IS_FLOAT
        | SIFT_SOA_MEAS_FLOAT_SOA
        | if any_special {
            SIFT_SOA_MEAS_HAS_SPECIAL
        } else {
            0
        };
    put_meas_head(out, mflags, &cnt, &flg, rows);
    if any_special {
        let spv: Vec<u64> = pms.iter().map(|p| u64::from(p.scale_or_special)).collect();
        put_sub_vec(out, &spv, false, false);
    }

    let pos_zero_bits = 0.0_f64.to_bits();
    let mut present = vec![0u8; n];
    let mut np = 0usize;
    let mut n_lo = 0usize;
    let mut n_ns = 0usize;
    let mut max_eq_min = true;
    for (i, pm) in pms.iter().enumerate() {
        if !float_meas_is_present(pm) {
            continue;
        }
        present[i] = 1;
        np += 1;
        if pm.words[1] != pos_zero_bits {
            n_lo += 1;
        }
        if pm.words[2] != pm.words[0] || pm.words[3] != pm.words[0] {
            n_ns += 1;
            if pm.words[2] != pm.words[3] {
                max_eq_min = false;
            }
        }
    }
    let mut fflags = 0u8;
    if np == n {
        fflags |= SIFT_SOA_FMEAS_ALL_PRESENT;
    }
    if n_lo > 0 {
        fflags |= SIFT_SOA_FMEAS_HAS_SUM_LO;
    }
    if n_ns > 0 {
        fflags |= SIFT_SOA_FMEAS_HAS_EXTREMA;
        if n_ns == np {
            fflags |= SIFT_SOA_FMEAS_ALL_NON_SING;
        }
        if max_eq_min {
            fflags |= SIFT_SOA_FMEAS_MIN_IS_MAX;
        }
    }
    out.push(fflags);
    if (fflags & SIFT_SOA_FMEAS_ALL_PRESENT) == 0 {
        put_bitmap(&present, out);
    }
    if np == 0 {
        return;
    }
    let sum_hi: Vec<f64> = pms
        .iter()
        .enumerate()
        .filter(|&(i, _)| present[i] != 0)
        .map(|(_, pm)| pm.sum_hi_f())
        .collect();
    pack_f8_vec(&sum_hi, out);

    if n_lo > 0 {
        let mut lo_bm = vec![0u8; np];
        let mut lo_vals = Vec::with_capacity(n_lo);
        let mut p = 0usize;
        for (i, pm) in pms.iter().enumerate() {
            if present[i] == 0 {
                continue;
            }
            if pm.words[1] != pos_zero_bits {
                lo_bm[p] = 1;
                lo_vals.push(pm.sum_lo_f());
            }
            p += 1;
        }
        put_bitmap(&lo_bm, out);
        pack_f8_vec(&lo_vals, out);
    }
    if n_ns > 0 {
        let mut ns_bm = (n_ns < np).then(|| vec![0u8; np]);
        let mut mins = Vec::with_capacity(n_ns);
        let mut maxs = (!max_eq_min).then(|| Vec::with_capacity(n_ns));
        let mut p = 0usize;
        for (i, pm) in pms.iter().enumerate() {
            if present[i] == 0 {
                continue;
            }
            if pm.words[2] != pm.words[0] || pm.words[3] != pm.words[0] {
                if let Some(bm) = ns_bm.as_mut() {
                    bm[p] = 1;
                }
                mins.push(pm.min_f());
                if let Some(mx) = maxs.as_mut() {
                    mx.push(pm.max_f());
                }
            }
            p += 1;
        }
        if let Some(bm) = ns_bm {
            put_bitmap(&bm, out);
        }
        pack_f8_vec(&mins, out);
        if let Some(mx) = maxs {
            pack_f8_vec(&mx, out);
        }
    }
}

#[inline(always)]
fn validate_float_fflags(sp: &mut Span<'_>) -> Option<u8> {
    let fflags = sp.read_u8()?;
    if (fflags & !SIFT_SOA_FMEAS_VALID_MASK) != 0 {
        return None;
    }
    if (fflags & SIFT_SOA_FMEAS_HAS_EXTREMA) == 0
        && (fflags & (SIFT_SOA_FMEAS_ALL_NON_SING | SIFT_SOA_FMEAS_MIN_IS_MAX)) != 0
    {
        return None;
    }
    Some(fflags)
}

/// Unpacks a columnar float payload into `dst` reusing caller scratch buffers.
pub(crate) fn unpack_float_payload_scratch(
    sp: &mut Span<'_>,
    n: usize,
    dst: &mut [PreaggMeasure],
    sc: &mut FloatDecodeScratch,
) -> bool {
    let Some(fflags) = validate_float_fflags(sp) else {
        return false;
    };
    let all_present = (fflags & SIFT_SOA_FMEAS_ALL_PRESENT) != 0;
    let np = if all_present {
        n
    } else {
        ensure_len(&mut sc.present, n);
        let Some(cnt) = get_bitmap_counted(sp, n, &mut sc.present[..n]) else {
            return false;
        };
        cnt
    };
    if np == 0 {
        return (fflags & (SIFT_SOA_FMEAS_HAS_SUM_LO | SIFT_SOA_FMEAS_HAS_EXTREMA)) == 0;
    }
    let Some(sum_hi) = unpack_f8_vec_opt(sp, np, &mut sc.sum_hi, &mut sc.iv) else {
        return false;
    };
    let has_lo = (fflags & SIFT_SOA_FMEAS_HAS_SUM_LO) != 0;
    let lo_vals = if has_lo {
        ensure_len(&mut sc.lo_bm, np);
        let Some(cnt) = get_bitmap_counted(sp, np, &mut sc.lo_bm[..np]) else {
            return false;
        };
        if cnt == 0 {
            return false;
        }
        let Some(v) = unpack_f8_vec_opt(sp, cnt, &mut sc.lo_vals, &mut sc.iv) else {
            return false;
        };
        v
    } else {
        F8Decoded::Const(0.0)
    };
    let has_ext = (fflags & SIFT_SOA_FMEAS_HAS_EXTREMA) != 0;
    let all_ns = (fflags & SIFT_SOA_FMEAS_ALL_NON_SING) != 0;
    let max_eq_min = (fflags & SIFT_SOA_FMEAS_MIN_IS_MAX) != 0;
    let (mins, maxs) = if has_ext {
        let n_ns = if all_ns {
            np
        } else {
            ensure_len(&mut sc.ns_bm, np);
            let Some(cnt) = get_bitmap_counted(sp, np, &mut sc.ns_bm[..np]) else {
                return false;
            };
            if cnt == 0 {
                return false;
            }
            cnt
        };
        let Some(mn) = unpack_f8_vec_opt(sp, n_ns, &mut sc.mins, &mut sc.iv) else {
            return false;
        };
        let mx = if max_eq_min {
            mn
        } else {
            let Some(m) = unpack_f8_vec_opt(sp, n_ns, &mut sc.maxs, &mut sc.iv) else {
                return false;
            };
            m
        };
        (mn, mx)
    } else {
        (F8Decoded::Const(0.0), F8Decoded::Const(0.0))
    };

    if all_present && !has_lo {
        if !has_ext {
            match sum_hi {
                F8Decoded::Const(hi) => {
                    for pm in &mut dst[..n] {
                        pm.set_float_parts(hi, 0.0, hi, hi);
                    }
                }
                F8Decoded::Slice(sl) => {
                    for (pm, &hi) in dst[..n].iter_mut().zip(sl) {
                        pm.set_float_parts(hi, 0.0, hi, hi);
                    }
                }
            }
            return true;
        }
        if all_ns {
            if max_eq_min {
                for (i, pm) in dst[..n].iter_mut().enumerate() {
                    let hi = sum_hi.get(i);
                    let mn = mins.get(i);
                    pm.set_float_parts(hi, 0.0, mn, mn);
                }
            } else {
                for (i, pm) in dst[..n].iter_mut().enumerate() {
                    pm.set_float_parts(sum_hi.get(i), 0.0, mins.get(i), maxs.get(i));
                }
            }
            return true;
        }
        let ns_bm = &sc.ns_bm[..np];
        let mut nsp = 0usize;
        for (i, (pm, &ns)) in dst[..n].iter_mut().zip(ns_bm).enumerate() {
            let hi = sum_hi.get(i);
            if ns != 0 {
                let mn = mins.get(nsp);
                let mx = if max_eq_min { mn } else { maxs.get(nsp) };
                nsp += 1;
                pm.set_float_parts(hi, 0.0, mn, mx);
            } else {
                pm.set_float_parts(hi, 0.0, hi, hi);
            }
        }
        return true;
    }
    let present_sl = if all_present {
        &[][..]
    } else {
        &sc.present[..n]
    };
    let lo_bm = if has_lo { &sc.lo_bm[..np] } else { &[][..] };
    let ns_bm = if has_ext && !all_ns {
        &sc.ns_bm[..np]
    } else {
        &[][..]
    };
    let mut p = 0usize;
    let mut lp = 0usize;
    let mut nsp = 0usize;
    for (i, pm) in dst.iter_mut().take(n).enumerate() {
        if !all_present && present_sl[i] == 0 {
            continue;
        }
        let hi = sum_hi.get(p);
        let lo = if has_lo && lo_bm[p] != 0 {
            let v = lo_vals.get(lp);
            lp += 1;
            v
        } else {
            0.0
        };
        let (mn, mx) = if has_ext && (all_ns || ns_bm[p] != 0) {
            let mn = mins.get(nsp);
            let mx = if max_eq_min { mn } else { maxs.get(nsp) };
            nsp += 1;
            (mn, mx)
        } else {
            (hi, hi)
        };
        pm.set_float_parts(hi, lo, mn, mx);
        p += 1;
    }
    true
}

/// Skips a columnar float8 vector without decoding its elements.
fn skip_f8_vec(sp: &mut Span<'_>, n: usize) -> bool {
    let Some(tag) = sp.read_u8() else {
        return false;
    };
    match tag {
        SIFT_SOA_F8_OMIT => true,
        SIFT_SOA_F8_CONST => sp.take(8).is_some(),
        SIFT_SOA_F8_INT64 => skip_sub_vec(sp),
        SIFT_SOA_F8_SCALED_I64 => {
            let Some(s) = sp.read_u8() else {
                return false;
            };
            if s == 0 || s > SIFT_SOA_F8_SCALE_SHIFTS {
                return false;
            }
            skip_sub_vec(sp)
        }
        SIFT_SOA_F8_RAW => sp.take(n * 8).is_some(),
        _ => false,
    }
}

/// Skips a columnar float measure stream without decoding values, validating framing.
pub(crate) fn skip_float_meas(sp: &mut Span<'_>, n: usize, _bm_sc: &mut Vec<u8>) -> bool {
    skip_float_meas_inner(sp, n).is_some()
}

fn skip_float_meas_inner(sp: &mut Span<'_>, n: usize) -> Option<()> {
    let mflags = sp.read_u8()?;
    if (mflags & SIFT_SOA_MEAS_IS_FLOAT) == 0 || (mflags & SIFT_SOA_MEAS_FLOAT_SOA) == 0 {
        return None;
    }
    if (mflags & SIFT_SOA_MEAS_CNT_ALIAS_ROWS) == 0 {
        skip_sub_vec(sp).then_some(())?;
    }
    skip_sub_vec(sp).then_some(())?;
    if (mflags & SIFT_SOA_MEAS_SPLIT_EXTREMA) != 0 {
        (skip_sub_vec(sp) && skip_sub_vec(sp)).then_some(())?;
    }
    if (mflags & SIFT_SOA_MEAS_HAS_SPECIAL) != 0 {
        skip_sub_vec(sp).then_some(())?;
    }
    let fflags = validate_float_fflags(sp)?;
    let np = if (fflags & SIFT_SOA_FMEAS_ALL_PRESENT) != 0 {
        n
    } else {
        count_bitmap_skip(sp, n)?
    };
    if np == 0 {
        return ((fflags & (SIFT_SOA_FMEAS_HAS_SUM_LO | SIFT_SOA_FMEAS_HAS_EXTREMA)) == 0)
            .then_some(());
    }
    skip_f8_vec(sp, np).then_some(())?;
    if (fflags & SIFT_SOA_FMEAS_HAS_SUM_LO) != 0 {
        let n_lo = count_bitmap_skip(sp, np)?;
        (n_lo > 0 && skip_f8_vec(sp, n_lo)).then_some(())?;
    }
    if (fflags & SIFT_SOA_FMEAS_HAS_EXTREMA) != 0 {
        let n_ns = if (fflags & SIFT_SOA_FMEAS_ALL_NON_SING) != 0 {
            np
        } else {
            count_bitmap_skip(sp, np)?
        };
        (n_ns > 0 && skip_f8_vec(sp, n_ns)).then_some(())?;
        if (fflags & SIFT_SOA_FMEAS_MIN_IS_MAX) == 0 {
            skip_f8_vec(sp, n_ns).then_some(())?;
        }
    }
    Some(())
}

/// Unpacks a columnar float measure stream reusing caller scratch buffers.
pub(crate) fn unpack_float_meas_scratch(
    sp: &mut Span<'_>,
    n: usize,
    rows: Option<&[u64]>,
    dst: &mut [PreaggMeasure],
    sc: &mut FloatDecodeScratch,
) -> bool {
    if dst.len() < n {
        return false;
    }
    ensure_len(&mut sc.cnt, n);
    ensure_len(&mut sc.flg, n);
    let Some(mflags) =
        get_meas_head_scratch::<true>(sp, n, rows, dst, &mut sc.cnt[..n], &mut sc.flg[..n])
    else {
        return false;
    };
    if (mflags & SIFT_SOA_MEAS_IS_FLOAT) == 0 || (mflags & SIFT_SOA_MEAS_FLOAT_SOA) == 0 {
        return false;
    }
    if (mflags & SIFT_SOA_MEAS_HAS_SPECIAL) != 0 {
        ensure_len(&mut sc.iv, n);
        if !get_sub_vec(sp, n, false, &mut sc.iv[..n]) {
            return false;
        }
        for (pm, &v) in dst[..n].iter_mut().zip(&sc.iv[..n]) {
            pm.scale_or_special = v as u32;
        }
    }
    unpack_float_payload_scratch(sp, n, dst, sc)
}

/// Unpacks only the sorted `sel` indices (`< n`) of a columnar float measure stream
/// into `dst[..sel.len()]`, skipping unselected elements in sub-vectors and bitmaps.
pub(crate) fn unpack_float_meas_sparse_scratch(
    data: &[u8],
    n: usize,
    rows: &[u64],
    rows_sparse: bool,
    sel: &[u32],
    dst: &mut [PreaggMeasure],
    sc: &mut FloatDecodeScratch,
) -> bool {
    let mut sp = Span::new(data);
    unpack_float_meas_sparse_span(&mut sp, n, Some(rows), rows_sparse, sel, dst, sc) && sp.is_empty()
}

/// Span-advancing variant of [`unpack_float_meas_sparse_scratch`] for embedded float
/// measures inside `FACT_SOA` streams.
pub(crate) fn unpack_float_meas_sparse_span(
    sp: &mut Span<'_>,
    n: usize,
    rows: Option<&[u64]>,
    rows_sparse: bool,
    sel: &[u32],
    dst: &mut [PreaggMeasure],
    sc: &mut FloatDecodeScratch,
) -> bool {
    unpack_float_meas_sparse_inner(sp, n, rows, rows_sparse, sel, dst, sc).is_some()
}

fn unpack_float_meas_sparse_inner(
    sp: &mut Span<'_>,
    n: usize,
    rows: Option<&[u64]>,
    rows_sparse: bool,
    sel: &[u32],
    dst: &mut [PreaggMeasure],
    sc: &mut FloatDecodeScratch,
) -> Option<()> {
    let k = sel.len();
    if dst.len() < k {
        return None;
    }
    let dst = &mut dst[..k];
    let mflags = sp.read_u8()?;
    if (mflags & SIFT_SOA_MEAS_IS_FLOAT) == 0 || (mflags & SIFT_SOA_MEAS_FLOAT_SOA) == 0 {
        return None;
    }
    ensure_len(&mut sc.cnt, k);
    ensure_len(&mut sc.flg, k);
    if (mflags & SIFT_SOA_MEAS_CNT_ALIAS_ROWS) != 0 {
        let r = rows?;
        if rows_sparse {
            if r.len() < k {
                return None;
            }
            sc.cnt[..k].copy_from_slice(&r[..k]);
        } else {
            if r.len() < n {
                return None;
            }
            sc.cnt[..k].iter_mut().zip(sel).for_each(|(s, &idx)| *s = r[idx as usize]);
        }
    } else if !get_sub_vec_sparse(sp, n, false, sel, &mut sc.cnt[..k]) {
        return None;
    }
    if !get_sub_vec_sparse(sp, n, false, sel, &mut sc.flg[..k]) {
        return None;
    }
    for ((slot, &c), &f) in dst.iter_mut().zip(&sc.cnt[..k]).zip(&sc.flg[..k]) {
        *slot = PreaggMeasure { count_nonnull: c, flags: f as u32, scale_or_special: 0, words: [0; 4] };
    }
    if (mflags & SIFT_SOA_MEAS_SPLIT_EXTREMA) != 0 {
        if !get_sub_vec_sparse(sp, n, false, sel, &mut sc.cnt[..k])
            || !get_sub_vec_sparse(sp, n, false, sel, &mut sc.flg[..k])
        {
            return None;
        }
        let lim = u64::from(SIFT_PM_COUNT_MASK);
        for ((slot, &c), &f) in dst.iter_mut().zip(&sc.cnt[..k]).zip(&sc.flg[..k]) {
            if c > lim || f > lim {
                return None;
            }
            slot.flags = (slot.flags & !SIFT_PM_EXTREMA_MASK)
                | ((c as u32) << SIFT_PM_COUNT_SHIFT_MIN)
                | ((f as u32) << SIFT_PM_COUNT_SHIFT_MAX);
        }
    }
    if (mflags & SIFT_SOA_MEAS_HAS_SPECIAL) != 0 {
        ensure_len(&mut sc.iv, k);
        if !get_sub_vec_sparse(sp, n, false, sel, &mut sc.iv[..k]) {
            return None;
        }
        dst.iter_mut().zip(&sc.iv[..k]).for_each(|(slot, &v)| slot.scale_or_special = v as u32);
    }
    let fflags = validate_float_fflags(sp)?;
    let all_present = (fflags & SIFT_SOA_FMEAS_ALL_PRESENT) != 0;
    let np = if all_present {
        sc.sel_si.clear();
        sc.sel_p.clear();
        for (si, &idx) in sel.iter().enumerate() {
            sc.sel_si.push(si as u32);
            sc.sel_p.push(idx);
        }
        n
    } else {
        bitmap_count_and_select_ranks(sp, n, sel, &mut sc.sel_si, &mut sc.sel_p)?
    };
    if np == 0 {
        return ((fflags & (SIFT_SOA_FMEAS_HAS_SUM_LO | SIFT_SOA_FMEAS_HAS_EXTREMA)) == 0).then_some(());
    }
    let has_lo = (fflags & SIFT_SOA_FMEAS_HAS_SUM_LO) != 0;
    let has_ext = (fflags & SIFT_SOA_FMEAS_HAS_EXTREMA) != 0;
    let all_ns = (fflags & SIFT_SOA_FMEAS_ALL_NON_SING) != 0;
    let max_eq_min = (fflags & SIFT_SOA_FMEAS_MIN_IS_MAX) != 0;
    if sc.sel_p.is_empty() {
        skip_f8_vec(sp, np).then_some(())?;
        if has_lo {
            let n_lo = count_bitmap_skip(sp, np)?;
            (n_lo > 0 && skip_f8_vec(sp, n_lo)).then_some(())?;
        }
        if has_ext {
            let n_ns = if all_ns { np } else { count_bitmap_skip(sp, np)? };
            (n_ns > 0 && skip_f8_vec(sp, n_ns)).then_some(())?;
            if !max_eq_min {
                skip_f8_vec(sp, n_ns).then_some(())?;
            }
        }
        return Some(());
    }

    let sum_hi = unpack_f8_vec_sparse(sp, np, &sc.sel_p, &mut sc.sum_hi, &mut sc.iv)?;
    let lo_vals = if has_lo {
        let n_lo = bitmap_count_and_select_ranks(sp, np, &sc.sel_p, &mut sc.lo_si, &mut sc.lo_p)?;
        if n_lo == 0 {
            return None;
        }
        if sc.lo_p.is_empty() {
            skip_f8_vec(sp, n_lo).then_some(())?;
            F8Decoded::Const(0.0)
        } else {
            unpack_f8_vec_sparse(sp, n_lo, &sc.lo_p, &mut sc.lo_vals, &mut sc.iv)?
        }
    } else {
        sc.lo_si.clear();
        F8Decoded::Const(0.0)
    };
    let (mins, maxs) = if has_ext {
        let (n_ns, ns_sel_is_all) = if all_ns {
            (np, true)
        } else {
            let cnt = bitmap_count_and_select_ranks(sp, np, &sc.sel_p, &mut sc.ns_si, &mut sc.ns_p)?;
            (cnt > 0).then_some((cnt, false))?
        };
        let ns_sel: &[u32] = if ns_sel_is_all { &sc.sel_p } else { &sc.ns_p };
        if ns_sel.is_empty() {
            (skip_f8_vec(sp, n_ns) && (max_eq_min || skip_f8_vec(sp, n_ns))).then_some(())?;
            (F8Decoded::Const(0.0), F8Decoded::Const(0.0))
        } else {
            let mn = unpack_f8_vec_sparse(sp, n_ns, ns_sel, &mut sc.mins, &mut sc.iv)?;
            let mx = if max_eq_min {
                mn
            } else {
                unpack_f8_vec_sparse(sp, n_ns, ns_sel, &mut sc.maxs, &mut sc.iv)?
            };
            (mn, mx)
        }
    } else {
        sc.ns_si.clear();
        (F8Decoded::Const(0.0), F8Decoded::Const(0.0))
    };

    let (mut li, mut ni) = (0usize, 0usize);
    for (pi, &si_u) in sc.sel_si.iter().enumerate() {
        let hi = sum_hi.get(pi);
        let lo = if li < sc.lo_si.len() && sc.lo_si[li] as usize == pi {
            li += 1;
            lo_vals.get(li - 1)
        } else {
            0.0
        };
        let (mn, mx) = if has_ext && all_ns {
            let mn = mins.get(pi);
            (mn, if max_eq_min { mn } else { maxs.get(pi) })
        } else if ni < sc.ns_si.len() && sc.ns_si[ni] as usize == pi {
            let mn = mins.get(ni);
            let mx = if max_eq_min { mn } else { maxs.get(ni) };
            ni += 1;
            (mn, mx)
        } else {
            (hi, hi)
        };
        dst[si_u as usize].set_float_parts(hi, lo, mn, mx);
    }
    Some(())
}

pub fn unpack_float_meas(sp: &mut Span<'_>, n: usize, rows: Option<&[u64]>, dst: &mut [PreaggMeasure]) -> bool {
    let mut sc = FloatDecodeScratch::default();
    unpack_float_meas_scratch(sp, n, rows, dst, &mut sc)
}
