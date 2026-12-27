//! x86-64 AVX2 column kernels replacing `src/col/f1/kern/avx2.c`.

#![cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]

use core::arch::x86_64::*;
use core::ffi::{c_char, c_void};
use core::ptr;
use core::slice;

use sift_simd::bits::{bits_and_count_avx2, bits_count_avx2, bits_to_flags_avx2, bits_to_idx_avx2};
use sift_simd::codec::{zone_notnull_avx2, zone_range_avx2};

use super::codec_kern::{cc_for_sel_u8_sc, cc_for_sel_u16_sc, cc_for_sel_u32_sc, zero_pad_bits};
use super::codec_kern_avx2::{
    cc_f8_from_keys_avx2, cc_for_i64_u8_avx2, cc_for_i64_u16_avx2, cc_for_i64_u32_avx2,
    cc_for_i64_u64_avx2, cc_for_sel_u64_avx2, cc_gather_u32_avx2, cc_range_u8_avx2,
    cc_range_u16_avx2, cc_range_u32_avx2, cc_range_u64_avx2,
};
use super::col_kern::{
    SiftColKernels, anc_match_vec, anc_one, anc32_one, call_zone_notnull, call_zone_range,
    colk_int_stats_sc, colk_tail, expand_parents_vec, str_contains_vec,
};

#[inline(always)]
unsafe fn lut8x32_avx2(p: *const u8, tlo: __m256i, thi: __m256i, pw: __m256i) -> u32 {
    // SAFETY: called inside AVX2 target feature; `p` holds 32 bytes.
    unsafe {
        let x = _mm256_loadu_si256(p.cast());
        let idx = _mm256_and_si256(_mm256_srli_epi16::<3>(x), _mm256_set1_epi8(0x0F));
        let b = _mm256_blendv_epi8(
            _mm256_shuffle_epi8(tlo, idx),
            _mm256_shuffle_epi8(thi, idx),
            x,
        );
        let m = _mm256_shuffle_epi8(pw, _mm256_and_si256(x, _mm256_set1_epi8(7)));
        !(_mm256_movemask_epi8(_mm256_cmpeq_epi8(
            _mm256_and_si256(b, m),
            _mm256_setzero_si256(),
        )) as u32)
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn colk_lut_u8_avx2(
    a: *const c_void,
    n: u32,
    lutbits: *const u64,
    bits: *mut u64,
) {
    let p = a.cast::<u8>();
    // SAFETY: AVX2 enabled; `lutbits` covers 256 bits (32 bytes).
    unsafe {
        let tlo = _mm256_broadcastsi128_si256(_mm_loadu_si128(lutbits.cast()));
        let thi = _mm256_broadcastsi128_si256(_mm_loadu_si128(lutbits.add(2).cast()));
        let pw = _mm256_set1_epi64x(0x8040_2010_0804_0201u64 as i64);
        let mut i = 0u32;
        while i + 64 <= n {
            let lo = u64::from(lut8x32_avx2(p.add(i as usize), tlo, thi, pw));
            let hi = u64::from(lut8x32_avx2(p.add(i as usize + 32), tlo, thi, pw));
            *bits.add((i / 64) as usize) = lo | (hi << 32);
            i += 64;
        }
        if i < n {
            let mut tmp = [0u8; 64];
            ptr::copy_nonoverlapping(p.add(i as usize), tmp.as_mut_ptr(), (n - i) as usize);
            let lo = u64::from(lut8x32_avx2(tmp.as_ptr(), tlo, thi, pw));
            let hi = u64::from(lut8x32_avx2(tmp.as_ptr().add(32), tlo, thi, pw));
            *bits.add((i / 64) as usize) = (lo | (hi << 32)) & colk_tail(n, i / 64);
        }
        zero_pad_bits(bits, n);
    }
}

#[inline(always)]
unsafe fn lut_wide_avx2<T: Copy + Default>(
    a: *const c_void,
    n: u32,
    lutbits: *const u64,
    bits: *mut u64,
    load8: impl Fn(*const T) -> __m256i,
) {
    let p = a.cast::<T>();
    // SAFETY: called inside AVX2 target feature; `lutbits` covers all codes in `a`.
    unsafe {
        let v31 = _mm256_set1_epi32(31);
        let eval_word = |src: *const T| -> u64 {
            let mut m = 0u64;
            for k in 0..8usize {
                let x = load8(src.add(8 * k));
                let w =
                    _mm256_i32gather_epi32::<4>(lutbits.cast::<i32>(), _mm256_srli_epi32::<5>(x));
                let sh = _mm256_sub_epi32(v31, _mm256_and_si256(x, v31));
                let b8 = _mm256_movemask_ps(_mm256_castsi256_ps(_mm256_sllv_epi32(w, sh))) as u32;
                m |= u64::from(b8) << (8 * k);
            }
            m
        };
        let mut i = 0u32;
        while i + 64 <= n {
            *bits.add((i / 64) as usize) = eval_word(p.add(i as usize));
            i += 64;
        }
        if i < n {
            let mut tmp = [T::default(); 64];
            ptr::copy_nonoverlapping(p.add(i as usize), tmp.as_mut_ptr(), (n - i) as usize);
            *bits.add((i / 64) as usize) = eval_word(tmp.as_ptr()) & colk_tail(n, i / 64);
        }
        zero_pad_bits(bits, n);
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn colk_lut_u16_avx2(
    a: *const c_void,
    n: u32,
    lutbits: *const u64,
    bits: *mut u64,
) {
    // SAFETY: AVX2 enabled; `src` holds 8 u16s.
    unsafe {
        lut_wide_avx2::<u16>(a, n, lutbits, bits, |src| {
            _mm256_cvtepu16_epi32(_mm_loadu_si128(src.cast()))
        });
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn colk_lut_u32_avx2(
    a: *const c_void,
    n: u32,
    lutbits: *const u64,
    bits: *mut u64,
) {
    // SAFETY: AVX2 enabled; `src` holds 8 u32s.
    unsafe { lut_wide_avx2::<u32>(a, n, lutbits, bits, |src| _mm256_loadu_si256(src.cast())) };
}

#[inline(always)]
unsafe fn bits_op_avx2(
    dst: *mut u64,
    src: *const u64,
    nwords: u32,
    vop: impl Fn(__m256i, __m256i) -> __m256i,
    sop: impl Fn(u64, u64) -> u64,
) {
    let n = nwords as usize;
    // SAFETY: called inside AVX2 target feature; `dst` and `src` may alias.
    unsafe {
        let mut i = 0usize;
        while i + 4 <= n {
            let a = _mm256_loadu_si256(dst.add(i).cast());
            let b = _mm256_loadu_si256(src.add(i).cast());
            _mm256_storeu_si256(dst.add(i).cast(), vop(a, b));
            i += 4;
        }
        while i < n {
            *dst.add(i) = sop(*dst.add(i), *src.add(i));
            i += 1;
        }
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn colk_bits_and_avx2(dst: *mut u64, src: *const u64, nwords: u32) {
    // SAFETY: AVX2 enabled.
    unsafe {
        bits_op_avx2(
            dst,
            src,
            nwords,
            |a, b| _mm256_and_si256(a, b),
            |a, b| a & b,
        )
    };
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn colk_bits_or_avx2(dst: *mut u64, src: *const u64, nwords: u32) {
    // SAFETY: AVX2 enabled.
    unsafe { bits_op_avx2(dst, src, nwords, |a, b| _mm256_or_si256(a, b), |a, b| a | b) };
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn colk_bits_andnot_avx2(dst: *mut u64, src: *const u64, nwords: u32) {
    // SAFETY: AVX2 enabled.
    unsafe {
        bits_op_avx2(
            dst,
            src,
            nwords,
            |a, b| _mm256_andnot_si256(b, a),
            |a, b| a & !b,
        );
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn colk_bits_count_avx2(a: *const u64, nwords: u32) -> u64 {
    if nwords == 0 {
        return 0;
    }
    // SAFETY: AVX2 enabled.
    unsafe { bits_count_avx2(slice::from_raw_parts(a, nwords as usize)) }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn colk_bits_and_count_avx2(a: *const u64, b: *const u64, nwords: u32) -> u64 {
    if nwords == 0 {
        return 0;
    }
    // SAFETY: AVX2 enabled.
    unsafe {
        bits_and_count_avx2(
            slice::from_raw_parts(a, nwords as usize),
            slice::from_raw_parts(b, nwords as usize),
        )
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn colk_bits_to_idx_avx2(
    bits: *const u64,
    nwords: u32,
    base: u32,
    idx: *mut u32,
) -> u32 {
    if nwords == 0 {
        return 0;
    }
    // SAFETY: AVX2 enabled; `idx` has room for all set bits + `SIFT_COL_IDXPAD`.
    unsafe {
        bits_to_idx_avx2(
            slice::from_raw_parts(bits, nwords as usize),
            base,
            slice::from_raw_parts_mut(idx, (nwords as usize) * 64 + 16),
        ) as u32
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn colk_zone_range_avx2(
    mn: *const i64,
    mx: *const i64,
    n: u32,
    lo: i64,
    hi: i64,
    keep: *mut u64,
) {
    // SAFETY: AVX2 enabled.
    unsafe {
        call_zone_range(mn, mx, n, lo, hi, keep, |a, b, l, h, k| {
            zone_range_avx2(a, b, l, h, k)
        })
    };
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn colk_zone_set_avx2(
    set: *const [u64; 4],
    n: u32,
    probe: *const u64,
    keep: *mut u64,
) {
    // SAFETY: AVX2 enabled.
    unsafe {
        let pr = _mm256_loadu_si256(probe.cast());
        let mut w = 0u32;
        while (w + 1) * 64 <= n {
            let mut m = 0u64;
            for j in 0..64u32 {
                let s = _mm256_loadu_si256(set.add((w * 64 + j) as usize).cast());
                m |= u64::from(_mm256_testz_si256(s, pr) == 0) << j;
            }
            *keep.add(w as usize) &= m;
            w += 1;
        }
        if w * 64 < n {
            let mut m = 0u64;
            let mut j = 0u32;
            while w * 64 + j < n {
                let s = _mm256_loadu_si256(set.add((w * 64 + j) as usize).cast());
                m |= u64::from(_mm256_testz_si256(s, pr) == 0) << j;
                j += 1;
            }
            *keep.add(w as usize) &= m | !colk_tail(n, w);
        }
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn colk_zone_notnull_avx2(
    nnull: *const u32,
    nvals: *const u32,
    n: u32,
    keep: *mut u64,
) {
    // SAFETY: AVX2 enabled.
    unsafe { call_zone_notnull(nnull, nvals, n, keep, |a, b, k| zone_notnull_avx2(a, b, k)) };
}

#[inline(always)]
unsafe fn unpack8_avx2(
    g: *const u8,
    lane1: usize,
    ca: __m256i,
    cb: __m256i,
    vs: __m256i,
    vs2: __m256i,
    mask: __m256i,
    wide: bool,
) -> __m256i {
    // SAFETY: called inside AVX2 target feature; `g` has `SIFT_COL_PAD` slack.
    unsafe {
        let lo = _mm256_castsi128_si256(_mm_loadu_si128(g.cast()));
        let w = _mm256_inserti128_si256::<1>(lo, _mm_loadu_si128(g.add(lane1).cast()));
        let base = _mm256_srlv_epi32(_mm256_shuffle_epi8(w, ca), vs);
        let full = if !wide {
            base
        } else {
            let hi = _mm256_sllv_epi32(_mm256_srli_epi32::<24>(_mm256_shuffle_epi8(w, cb)), vs2);
            _mm256_or_si256(base, hi)
        };
        _mm256_and_si256(full, mask)
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn colk_unpack_avx2(src: *const u8, bits: u32, n: u32, dst: *mut u32) {
    let wide = bits > 25;
    let lane1 = ((4 * bits) >> 3) as usize;
    let (mut ca, mut cb, mut sh, mut sh2) = ([0u8; 32], [0u8; 32], [0u32; 8], [0u32; 8]);
    for j in 0..8u32 {
        let rel = j * bits - if j >= 4 { 8 * (lane1 as u32) } else { 0 };
        sh[j as usize] = rel & 7;
        sh2[j as usize] = 32 - (rel & 7);
        let b = (rel >> 3) as u8;
        let o = ((j >> 2) * 16 + (j & 3) * 4) as usize;
        ca[o..o + 4].copy_from_slice(&[b, b + 1, b + 2, b + 3]);
        cb[o..o + 4].copy_from_slice(&[b + 1, b + 2, b + 3, b + 4]);
    }
    // SAFETY: AVX2 enabled; `src` has `SIFT_COL_PAD` trailing bytes.
    unsafe {
        let (va, vb) = (
            _mm256_loadu_si256(ca.as_ptr().cast()),
            _mm256_loadu_si256(cb.as_ptr().cast()),
        );
        let (vs, vs2) = (
            _mm256_loadu_si256(sh.as_ptr().cast()),
            _mm256_loadu_si256(sh2.as_ptr().cast()),
        );
        let mask = _mm256_set1_epi32(
            (if bits >= 32 {
                u32::MAX
            } else {
                (1u32 << bits) - 1
            }) as i32,
        );
        let mut i = 0u32;
        while i + 8 <= n {
            let v = unpack8_avx2(
                src.add(((i >> 3) as usize) * (bits as usize)),
                lane1,
                va,
                vb,
                vs,
                vs2,
                mask,
                wide,
            );
            _mm256_storeu_si256(dst.add(i as usize).cast(), v);
            i += 8;
        }
        if i < n {
            let mut tmp = [0u32; 8];
            let v = unpack8_avx2(
                src.add(((i >> 3) as usize) * (bits as usize)),
                lane1,
                va,
                vb,
                vs,
                vs2,
                mask,
                wide,
            );
            _mm256_storeu_si256(tmp.as_mut_ptr().cast(), v);
            ptr::copy_nonoverlapping(tmp.as_ptr(), dst.add(i as usize), (n - i) as usize);
        }
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn colk_int_stats_avx2(
    a: *const i64,
    n: u32,
    mn: *mut i64,
    mx: *mut i64,
    sum: *mut i64,
    sq: *mut u64,
) {
    // SAFETY: AVX2 enabled; `a` holds `n` i64s.
    unsafe {
        let mut i = 0u32;
        let mut s = 0u64;
        let mut lo = i64::MAX;
        let mut hi = i64::MIN;
        let mut q0 = 0u64;
        let mut q1 = 0u64;
        if n >= 4 {
            let m32 = _mm256_set1_epi64x(0xFFFF_FFFF);
            let mut vs = _mm256_setzero_si256();
            let mut vq0 = _mm256_setzero_si256();
            let mut vq1 = _mm256_setzero_si256();
            let mut vlo = _mm256_set1_epi64x(i64::MAX);
            let mut vhi = _mm256_set1_epi64x(i64::MIN);
            while i + 4 <= n {
                let v = _mm256_loadu_si256(a.add(i as usize).cast());
                let sqr = _mm256_mul_epi32(v, v);
                vs = _mm256_add_epi64(vs, v);
                vq0 = _mm256_add_epi64(vq0, _mm256_and_si256(sqr, m32));
                vq1 = _mm256_add_epi64(vq1, _mm256_srli_epi64::<32>(sqr));
                vlo = _mm256_blendv_epi8(vlo, v, _mm256_cmpgt_epi64(vlo, v));
                vhi = _mm256_blendv_epi8(vhi, v, _mm256_cmpgt_epi64(v, vhi));
                i += 4;
            }
            let (mut tl, mut th) = ([0i64; 4], [0i64; 4]);
            let (mut ts, mut t0, mut t1) = ([0u64; 4], [0u64; 4], [0u64; 4]);
            _mm256_storeu_si256(tl.as_mut_ptr().cast(), vlo);
            _mm256_storeu_si256(th.as_mut_ptr().cast(), vhi);
            _mm256_storeu_si256(ts.as_mut_ptr().cast(), vs);
            _mm256_storeu_si256(t0.as_mut_ptr().cast(), vq0);
            _mm256_storeu_si256(t1.as_mut_ptr().cast(), vq1);
            for j in 0..4 {
                lo = lo.min(tl[j]);
                hi = hi.max(th[j]);
                s = s.wrapping_add(ts[j]);
                q0 = q0.wrapping_add(t0[j]);
                q1 = q1.wrapping_add(t1[j]);
            }
        }
        let (mut rmn, mut rmx, mut rsum, mut rsq) = (i64::MAX, i64::MIN, 0i64, [0u64; 2]);
        colk_int_stats_sc(
            a.add(i as usize),
            n - i,
            &mut rmn,
            &mut rmx,
            &mut rsum,
            rsq.as_mut_ptr(),
        );
        *mn = lo.min(rmn);
        *mx = hi.max(rmx);
        *sum = s.wrapping_add(rsum as u64) as i64;
        *sq = q0.wrapping_add(rsq[0]);
        *sq.add(1) = q1.wrapping_add(rsq[1]);
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn colk_gather_stats_avx2(
    a: *const i64,
    idx: *const u32,
    n: u32,
    sum: *mut i64,
    mn: *mut i64,
    mx: *mut i64,
) {
    // SAFETY: AVX2 enabled.
    unsafe {
        let mut i = 0u32;
        let mut s = 0u64;
        let mut lo = i64::MAX;
        let mut hi = i64::MIN;
        if n >= 4 {
            let mut vs = _mm256_setzero_si256();
            let mut vlo = _mm256_set1_epi64x(i64::MAX);
            let mut vhi = _mm256_set1_epi64x(i64::MIN);
            while i + 4 <= n {
                let vi = _mm_loadu_si128(idx.add(i as usize).cast());
                let v = _mm256_i32gather_epi64::<8>(a, vi);
                vs = _mm256_add_epi64(vs, v);
                vlo = _mm256_blendv_epi8(vlo, v, _mm256_cmpgt_epi64(vlo, v));
                vhi = _mm256_blendv_epi8(vhi, v, _mm256_cmpgt_epi64(v, vhi));
                i += 4;
            }
            let (mut tl, mut th, mut ts) = ([0i64; 4], [0i64; 4], [0u64; 4]);
            _mm256_storeu_si256(tl.as_mut_ptr().cast(), vlo);
            _mm256_storeu_si256(th.as_mut_ptr().cast(), vhi);
            _mm256_storeu_si256(ts.as_mut_ptr().cast(), vs);
            for j in 0..4 {
                lo = lo.min(tl[j]);
                hi = hi.max(th[j]);
                s = s.wrapping_add(ts[j]);
            }
        }
        while i < n {
            let v = *a.add(*idx.add(i as usize) as usize);
            s = s.wrapping_add(v as u64);
            lo = lo.min(v);
            hi = hi.max(v);
            i += 1;
        }
        *sum = s as i64;
        *mn = lo;
        *mx = hi;
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn colk_bits_to_flags_avx2(bits: *const u64, n: u32, flags: *mut u8) {
    if n == 0 {
        return;
    }
    // SAFETY: AVX2 enabled; caller pads `flags` to `SIFT_COL_PAD`.
    unsafe {
        bits_to_flags_avx2(
            slice::from_raw_parts(bits, (n as usize).div_ceil(64)),
            n as usize,
            slice::from_raw_parts_mut(flags, (n as usize).div_ceil(64) * 64),
        );
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn colk_expand_parents_avx2(end: *const u32, np: u32, parent: *mut u32) {
    // SAFETY: AVX2 enabled; caller allocates `SIFT_COL_PAD` trailing bytes on `parent`.
    unsafe {
        expand_parents_vec::<__m256i, 8>(
            end,
            np,
            parent,
            |p| _mm256_set1_epi32(p as i32),
            |dst, v| _mm256_storeu_si256(dst.cast(), v),
        );
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn colk_str_contains_avx2(
    out: *mut u64,
    bytes: *const c_char,
    off: *const u32,
    n: u32,
    needle: *const c_char,
    m: u32,
    fold: bool,
) {
    let span = (m as usize).saturating_sub(1);
    // SAFETY: AVX2 enabled.
    unsafe {
        str_contains_vec::<32>(
            out,
            bytes,
            off,
            n,
            needle,
            m,
            fold,
            |fb, lb, fm, lm, buf, pos| {
                let va = _mm256_cmpeq_epi8(
                    _mm256_or_si256(
                        _mm256_loadu_si256(buf.add(pos).cast()),
                        _mm256_set1_epi8(fm as i8),
                    ),
                    _mm256_set1_epi8(fb as i8),
                );
                let vb = _mm256_cmpeq_epi8(
                    _mm256_or_si256(
                        _mm256_loadu_si256(buf.add(pos + span).cast()),
                        _mm256_set1_epi8(lm as i8),
                    ),
                    _mm256_set1_epi8(lb as i8),
                );
                u64::from(_mm256_movemask_epi8(_mm256_and_si256(va, vb)) as u32)
            },
        );
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn colk_anc_match_avx2(
    a: *const i64,
    n: u32,
    c: u64,
    xor_mask: u64,
    bmin: u64,
    bmax: u64,
    bits: *mut u64,
) {
    // SAFETY: AVX2 enabled.
    unsafe {
        let vc = _mm256_set1_epi64x(c as i64);
        let vf = _mm256_set1_epi64x(xor_mask as i64);
        let sign = _mm256_set1_epi64x(i64::MIN);
        let vmin_s = _mm256_set1_epi64x((bmin ^ (1u64 << 63)) as i64);
        let vmax_s = _mm256_set1_epi64x((bmax ^ (1u64 << 63)) as i64);
        let zero = _mm256_setzero_si256();
        anc_match_vec::<i64, 4>(
            a,
            n,
            bits,
            |p| {
                let x = _mm256_xor_si256(_mm256_loadu_si256(p.cast()), vf);
                let b = _mm256_and_si256(x, _mm256_sub_epi64(zero, x));
                let t = _mm256_add_epi64(
                    _mm256_slli_epi64::<1>(_mm256_and_si256(vc, _mm256_sub_epi64(zero, b))),
                    b,
                );
                let bs = _mm256_xor_si256(b, sign);
                let ok = _mm256_andnot_si256(
                    _mm256_cmpgt_epi64(bs, vmax_s),
                    _mm256_andnot_si256(_mm256_cmpgt_epi64(vmin_s, bs), _mm256_cmpeq_epi64(x, t)),
                );
                u64::from(_mm256_movemask_pd(_mm256_castsi256_pd(ok)) as u32)
            },
            |v| anc_one(v, c, xor_mask, bmin, bmax),
        );
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn colk_anc_match32_avx2(
    a: *const u32,
    n: u32,
    base: u32,
    c: u32,
    bmin: u32,
    bmax: u32,
    bits: *mut u64,
) {
    // SAFETY: AVX2 enabled.
    unsafe {
        let (vb, vc) = (_mm256_set1_epi32(base as i32), _mm256_set1_epi32(c as i32));
        let (sign, zero) = (_mm256_set1_epi32(i32::MIN), _mm256_setzero_si256());
        let vmin_s = _mm256_set1_epi32((bmin ^ 0x8000_0000) as i32);
        let vmax_s = _mm256_set1_epi32((bmax ^ 0x8000_0000) as i32);
        let nw = (n as usize).div_ceil(64);
        if nw > 0 {
            slice::from_raw_parts_mut(bits, nw).fill(0);
        }
        let mut i = 0u32;
        while i + 8 <= n {
            let x = _mm256_add_epi32(_mm256_loadu_si256(a.add(i as usize).cast()), vb);
            let b = _mm256_and_si256(x, _mm256_sub_epi32(zero, x));
            let bs = _mm256_xor_si256(b, sign);
            let eq = _mm256_cmpeq_epi32(
                _mm256_srli_epi32::<1>(_mm256_sub_epi32(x, b)),
                _mm256_and_si256(vc, _mm256_sub_epi32(zero, b)),
            );
            let in_range = _mm256_andnot_si256(
                _mm256_cmpgt_epi32(vmin_s, bs),
                _mm256_andnot_si256(_mm256_cmpgt_epi32(bs, vmax_s), eq),
            );
            *bits.add((i >> 6) as usize) |=
                u64::from(_mm256_movemask_ps(_mm256_castsi256_ps(in_range)) as u32) << (i & 63);
            i += 8;
        }
        for idx in i..n {
            if anc32_one(*a.add(idx as usize), base, c, bmin, bmax) {
                *bits.add((idx >> 6) as usize) |= 1u64 << (idx & 63);
            }
        }
    }
}

pub(crate) const COL_TABLE_AVX2: SiftColKernels = SiftColKernels {
    range: [
        cc_range_u8_avx2,
        cc_range_u16_avx2,
        cc_range_u32_avx2,
        cc_range_u64_avx2,
    ],
    lut: [colk_lut_u8_avx2, colk_lut_u16_avx2, colk_lut_u32_avx2],
    bits_and: colk_bits_and_avx2,
    bits_or: colk_bits_or_avx2,
    bits_andnot: colk_bits_andnot_avx2,
    bits_count: colk_bits_count_avx2,
    bits_and_count: colk_bits_and_count_avx2,
    bits_to_idx: colk_bits_to_idx_avx2,
    zone_range: colk_zone_range_avx2,
    zone_set: colk_zone_set_avx2,
    zone_notnull: colk_zone_notnull_avx2,
    unpack: colk_unpack_avx2,
    for_i64: [
        cc_for_i64_u8_avx2,
        cc_for_i64_u16_avx2,
        cc_for_i64_u32_avx2,
        cc_for_i64_u64_avx2,
    ],
    for_i64_sel: [
        cc_for_sel_u8_sc,
        cc_for_sel_u16_sc,
        cc_for_sel_u32_sc,
        cc_for_sel_u64_avx2,
    ],
    gather_u32: cc_gather_u32_avx2,
    int_stats: colk_int_stats_avx2,
    gather_stats: colk_gather_stats_avx2,
    f8_from_keys: cc_f8_from_keys_avx2,
    bits_to_flags: colk_bits_to_flags_avx2,
    expand_parents: colk_expand_parents_avx2,
    str_contains: colk_str_contains_avx2,
    anc_match: colk_anc_match_avx2,
    anc_match32: colk_anc_match32_avx2,
};
