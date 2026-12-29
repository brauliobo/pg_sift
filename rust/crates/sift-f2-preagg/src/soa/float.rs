//! Columnar float8 vector sub-codecs (`F8_OMIT..F8_SCALED_I64`) for PAG2 v8/v9 SoA blocks.

use crate::soa::codec::SIFT_SOA_F8_CONST;
use crate::soa::codec::SIFT_SOA_F8_INT64;
use crate::soa::codec::SIFT_SOA_F8_OMIT;
use crate::soa::codec::SIFT_SOA_F8_RAW;
use crate::soa::codec::SIFT_SOA_F8_SCALE_SHIFTS;
use crate::soa::codec::SIFT_SOA_F8_SCALED_I64;
use crate::soa::codec::SIFT_SOA_FMEAS_ALL_NON_SING;
use crate::soa::codec::SIFT_SOA_FMEAS_ALL_PRESENT;
use crate::soa::codec::SIFT_SOA_FMEAS_HAS_EXTREMA;
use crate::soa::codec::SIFT_SOA_FMEAS_HAS_SUM_LO;
use crate::soa::codec::SIFT_SOA_FMEAS_MIN_IS_MAX;
use crate::soa::codec::SIFT_SOA_FMEAS_VALID_MASK;
use crate::soa::codec::SIFT_SOA_MEAS_CNT_ALIAS_ROWS;
use crate::soa::codec::SIFT_SOA_MEAS_FLOAT_SOA;
use crate::soa::codec::SIFT_SOA_MEAS_HAS_SPECIAL;
use crate::soa::codec::SIFT_SOA_MEAS_IS_FLOAT;
use crate::soa::codec::SIFT_SOA_MEAS_SPLIT_EXTREMA;
use crate::soa::codec::get_bitmap_counted;
use crate::soa::codec::get_meas_head_scratch;
use crate::soa::codec::get_sub_vec;
use crate::soa::codec::put_bitmap;
use crate::soa::codec::put_meas_head;
use crate::soa::codec::put_sub_vec;
use crate::soa::codec::skip_sub_vec;
use crate::wire::{
    PreaggMeasure, SIFT_PM_HAS_NAN, SIFT_PM_HAS_NINF, SIFT_PM_HAS_NONNAN, SIFT_PM_HAS_PINF, Span,
};

#[inline(always)]
fn ensure_len<T: Clone + Default>(v: &mut Vec<T>, n: usize) {
    if v.len() < n {
        v.resize(n, T::default());
    }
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

fn unpack_f8_vec_scratch(sp: &mut Span<'_>, n: usize, out: &mut [f64], iv: &mut Vec<u64>) -> bool {
    if out.len() < n {
        return false;
    }
    let out = &mut out[..n];
    let Some(tag) = sp.read_u8() else {
        return false;
    };
    match tag {
        SIFT_SOA_F8_OMIT => {
            out.fill(0.0);
            true
        }
        SIFT_SOA_F8_CONST => {
            let Some(v) = sp.read_f64_le() else {
                return false;
            };
            out.fill(v);
            true
        }
        SIFT_SOA_F8_INT64 | SIFT_SOA_F8_SCALED_I64 => {
            let shift = if tag == SIFT_SOA_F8_SCALED_I64 {
                let Some(s) = sp.read_u8() else {
                    return false;
                };
                if s == 0 || s > SIFT_SOA_F8_SCALE_SHIFTS {
                    return false;
                }
                i32::from(s)
            } else {
                0
            };
            ensure_len(iv, n);
            if !get_sub_vec(sp, n, true, &mut iv[..n]) {
                return false;
            }
            if shift == 0 {
                for (o, &v) in out.iter_mut().zip(&iv[..n]) {
                    *o = (v as i64) as f64;
                }
            } else {
                let scale = 2.0_f64.powi(-shift);
                for (o, &v) in out.iter_mut().zip(&iv[..n]) {
                    *o = ((v as i64) as f64) * scale;
                }
            }
            true
        }
        SIFT_SOA_F8_RAW => {
            let Some(raw) = sp.take(n * 8) else {
                return false;
            };
            for (slot, c) in out.iter_mut().zip(raw.chunks_exact(8)) {
                *slot = f64::from_bits(u64::from_le_bytes([
                    c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7],
                ]));
            }
            true
        }
        _ => false,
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
    ensure_len(&mut sc.sum_hi, np);
    if !unpack_f8_vec_scratch(sp, np, &mut sc.sum_hi[..np], &mut sc.iv) {
        return false;
    }
    let has_lo = (fflags & SIFT_SOA_FMEAS_HAS_SUM_LO) != 0;
    let mut n_lo = 0usize;
    if has_lo {
        ensure_len(&mut sc.lo_bm, np);
        let Some(cnt) = get_bitmap_counted(sp, np, &mut sc.lo_bm[..np]) else {
            return false;
        };
        if cnt == 0 {
            return false;
        }
        n_lo = cnt;
        ensure_len(&mut sc.lo_vals, n_lo);
        if !unpack_f8_vec_scratch(sp, n_lo, &mut sc.lo_vals[..n_lo], &mut sc.iv) {
            return false;
        }
    }
    let has_ext = (fflags & SIFT_SOA_FMEAS_HAS_EXTREMA) != 0;
    let all_ns = (fflags & SIFT_SOA_FMEAS_ALL_NON_SING) != 0;
    let max_eq_min = (fflags & SIFT_SOA_FMEAS_MIN_IS_MAX) != 0;
    let mut n_ns = 0usize;
    if has_ext {
        n_ns = if all_ns {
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
        ensure_len(&mut sc.mins, n_ns);
        if !unpack_f8_vec_scratch(sp, n_ns, &mut sc.mins[..n_ns], &mut sc.iv) {
            return false;
        }
        if !max_eq_min {
            ensure_len(&mut sc.maxs, n_ns);
            if !unpack_f8_vec_scratch(sp, n_ns, &mut sc.maxs[..n_ns], &mut sc.iv) {
                return false;
            }
        }
    }

    let sum_hi = &sc.sum_hi[..np];
    let mins = &sc.mins[..n_ns];
    let maxs = if has_ext && !max_eq_min {
        &sc.maxs[..n_ns]
    } else {
        &[][..]
    };
    if all_present && !has_lo {
        if !has_ext {
            for (pm, &hi) in dst[..n].iter_mut().zip(sum_hi) {
                pm.set_float_parts(hi, 0.0, hi, hi);
            }
            return true;
        }
        if all_ns {
            if max_eq_min {
                for ((pm, &hi), &mn) in dst[..n].iter_mut().zip(sum_hi).zip(mins) {
                    pm.set_float_parts(hi, 0.0, mn, mn);
                }
            } else {
                for (((pm, &hi), &mn), &mx) in
                    dst[..n].iter_mut().zip(sum_hi).zip(mins).zip(maxs)
                {
                    pm.set_float_parts(hi, 0.0, mn, mx);
                }
            }
            return true;
        }
        let ns_bm = &sc.ns_bm[..np];
        let mut nsp = 0usize;
        if max_eq_min {
            for ((pm, &hi), &ns) in dst[..n].iter_mut().zip(sum_hi).zip(ns_bm) {
                if ns != 0 {
                    let mn = mins[nsp];
                    nsp += 1;
                    pm.set_float_parts(hi, 0.0, mn, mn);
                } else {
                    pm.set_float_parts(hi, 0.0, hi, hi);
                }
            }
        } else {
            for ((pm, &hi), &ns) in dst[..n].iter_mut().zip(sum_hi).zip(ns_bm) {
                if ns != 0 {
                    let mn = mins[nsp];
                    let mx = maxs[nsp];
                    nsp += 1;
                    pm.set_float_parts(hi, 0.0, mn, mx);
                } else {
                    pm.set_float_parts(hi, 0.0, hi, hi);
                }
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
    let lo_vals = &sc.lo_vals[..n_lo];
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
        let hi = sum_hi[p];
        let lo = if has_lo && lo_bm[p] != 0 {
            let v = lo_vals[lp];
            lp += 1;
            v
        } else {
            0.0
        };
        let (mn, mx) = if has_ext && (all_ns || ns_bm[p] != 0) {
            let mn = mins[nsp];
            let mx = if max_eq_min { mn } else { maxs[nsp] };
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
pub(crate) fn skip_float_meas(sp: &mut Span<'_>, n: usize, bm_sc: &mut Vec<u8>) -> bool {
    let Some(mflags) = sp.read_u8() else {
        return false;
    };
    if (mflags & SIFT_SOA_MEAS_IS_FLOAT) == 0 || (mflags & SIFT_SOA_MEAS_FLOAT_SOA) == 0 {
        return false;
    }
    if (mflags & SIFT_SOA_MEAS_CNT_ALIAS_ROWS) == 0 && !skip_sub_vec(sp) {
        return false;
    }
    if !skip_sub_vec(sp) {
        return false;
    }
    if (mflags & SIFT_SOA_MEAS_SPLIT_EXTREMA) != 0 && (!skip_sub_vec(sp) || !skip_sub_vec(sp)) {
        return false;
    }
    if (mflags & SIFT_SOA_MEAS_HAS_SPECIAL) != 0 && !skip_sub_vec(sp) {
        return false;
    }
    let Some(fflags) = validate_float_fflags(sp) else {
        return false;
    };
    let np = if (fflags & SIFT_SOA_FMEAS_ALL_PRESENT) != 0 {
        n
    } else {
        ensure_len(bm_sc, n);
        let Some(cnt) = get_bitmap_counted(sp, n, &mut bm_sc[..n]) else {
            return false;
        };
        cnt
    };
    if np == 0 {
        return (fflags & (SIFT_SOA_FMEAS_HAS_SUM_LO | SIFT_SOA_FMEAS_HAS_EXTREMA)) == 0;
    }
    if !skip_f8_vec(sp, np) {
        return false;
    }
    if (fflags & SIFT_SOA_FMEAS_HAS_SUM_LO) != 0 {
        ensure_len(bm_sc, np);
        let Some(n_lo) = get_bitmap_counted(sp, np, &mut bm_sc[..np]) else {
            return false;
        };
        if n_lo == 0 || !skip_f8_vec(sp, n_lo) {
            return false;
        }
    }
    if (fflags & SIFT_SOA_FMEAS_HAS_EXTREMA) != 0 {
        let n_ns = if (fflags & SIFT_SOA_FMEAS_ALL_NON_SING) != 0 {
            np
        } else {
            ensure_len(bm_sc, np);
            let Some(cnt) = get_bitmap_counted(sp, np, &mut bm_sc[..np]) else {
                return false;
            };
            if cnt == 0 {
                return false;
            }
            cnt
        };
        if !skip_f8_vec(sp, n_ns) {
            return false;
        }
        if (fflags & SIFT_SOA_FMEAS_MIN_IS_MAX) == 0 && !skip_f8_vec(sp, n_ns) {
            return false;
        }
    }
    true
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

pub fn unpack_float_meas(
    sp: &mut Span<'_>,
    n: usize,
    rows: Option<&[u64]>,
    dst: &mut [PreaggMeasure],
) -> bool {
    let mut sc = FloatDecodeScratch::default();
    unpack_float_meas_scratch(sp, n, rows, dst, &mut sc)
}
