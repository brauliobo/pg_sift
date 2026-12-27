//! x86-64 AVX-512 column kernels replacing `src/col/f1/kern/avx512.c`.

#![cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]

use core::arch::x86_64::*;
use core::ffi::{c_char, c_void};
use core::slice;

use sift_simd::bits::{
    bits_and_count_avx512, bits_count_avx512, bits_to_flags_avx512, bits_to_idx_avx512,
};
use sift_simd::codec::{zone_notnull_avx512, zone_range_avx512};

use super::codec_kern::{cc_for_sel_u8_sc, cc_for_sel_u16_sc, cc_for_sel_u32_sc, zero_pad_bits};
use super::codec_kern_avx2::cc_for_sel_u64_avx2;
use super::codec_kern_avx512::{
    cc_f8_from_keys_avx512, cc_for_i64_u8_avx512, cc_for_i64_u16_avx512, cc_for_i64_u32_avx512,
    cc_for_i64_u64_avx512, cc_gather_u32_avx512, cc_range_u8_avx512, cc_range_u16_avx512,
    cc_range_u32_avx512, cc_range_u64_avx512,
};
use super::col_kern::{
    SiftColKernels, anc_match_vec, anc_one, anc32_one, call_zone_notnull, call_zone_range,
    colk_tail, expand_parents_vec, str_contains_vec,
};
use super::col_kern_avx2::colk_int_stats_avx2;

#[inline(always)]
unsafe fn lanes_mask(n: u32, i: u32, width: u32) -> u64 {
    // SAFETY: called inside BMI2 target feature.
    unsafe { _bzhi_u64(u64::MAX, (n - i).min(width)) }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn colk_lut_u8_avx512(
    a: *const c_void,
    n: u32,
    lutbits: *const u64,
    bits: *mut u64,
) {
    let p = a.cast::<u8>();
    // SAFETY: AVX-512 enabled.
    unsafe {
        let tlo = _mm512_broadcast_i32x4(_mm_loadu_si128(lutbits.cast()));
        let thi = _mm512_broadcast_i32x4(_mm_loadu_si128(lutbits.add(2).cast()));
        let pw = _mm512_set1_epi64(0x8040_2010_0804_0201u64 as i64);
        let m0f = _mm512_set1_epi8(0x0F);
        let m07 = _mm512_set1_epi8(7);
        for i in (0..n).step_by(64) {
            let k = lanes_mask(n, i, 64);
            let x = _mm512_maskz_loadu_epi8(k, p.add(i as usize).cast());
            let idx = _mm512_and_si512(_mm512_srli_epi16::<3>(x), m0f);
            let b = _mm512_mask_blend_epi8(
                _mm512_movepi8_mask(x),
                _mm512_shuffle_epi8(tlo, idx),
                _mm512_shuffle_epi8(thi, idx),
            );
            let m = _mm512_shuffle_epi8(pw, _mm512_and_si512(x, m07));
            *bits.add((i / 64) as usize) = _mm512_mask_test_epi8_mask(k, b, m);
        }
        zero_pad_bits(bits, n);
    }
}

#[inline(always)]
unsafe fn lut_wide_avx512<T>(
    a: *const c_void,
    n: u32,
    lutbits: *const u64,
    bits: *mut u64,
    load16: impl Fn(__mmask16, *const T) -> __m512i,
) {
    let p = a.cast::<T>();
    // SAFETY: called inside AVX-512 target feature.
    unsafe {
        let v1 = _mm512_set1_epi32(1);
        let v0 = _mm512_setzero_si512();
        for i in (0..n).step_by(64) {
            let mut m = 0u64;
            let mut j = 0u32;
            while j < 64 && i + j < n {
                let k = lanes_mask(n, i + j, 16) as __mmask16;
                let x = load16(k, p.add((i + j) as usize));
                let w = _mm512_mask_i32gather_epi32::<4>(
                    v0,
                    k,
                    _mm512_srli_epi32::<5>(x),
                    lutbits.cast(),
                );
                let hit = _mm512_mask_test_epi32_mask(k, w, _mm512_rolv_epi32(v1, x));
                m |= u64::from(hit) << j;
                j += 16;
            }
            *bits.add((i / 64) as usize) = m;
        }
        zero_pad_bits(bits, n);
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn colk_lut_u16_avx512(
    a: *const c_void,
    n: u32,
    lutbits: *const u64,
    bits: *mut u64,
) {
    // SAFETY: AVX-512 enabled.
    unsafe {
        lut_wide_avx512::<u16>(a, n, lutbits, bits, |k, src| {
            _mm512_cvtepu16_epi32(_mm256_maskz_loadu_epi16(k, src.cast()))
        });
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn colk_lut_u32_avx512(
    a: *const c_void,
    n: u32,
    lutbits: *const u64,
    bits: *mut u64,
) {
    // SAFETY: AVX-512 enabled.
    unsafe {
        lut_wide_avx512::<u32>(a, n, lutbits, bits, |k, src| {
            _mm512_maskz_loadu_epi32(k, src.cast())
        });
    }
}

#[inline(always)]
unsafe fn bits_op_avx512(
    dst: *mut u64,
    src: *const u64,
    nwords: u32,
    vop: impl Fn(__m512i, __m512i) -> __m512i,
) {
    // SAFETY: called inside AVX-512 target feature.
    unsafe {
        let mut i = 0u32;
        while i + 8 <= nwords {
            let a = _mm512_loadu_si512(dst.add(i as usize).cast());
            let b = _mm512_loadu_si512(src.add(i as usize).cast());
            _mm512_storeu_si512(dst.add(i as usize).cast(), vop(a, b));
            i += 8;
        }
        if i < nwords {
            let k = lanes_mask(nwords, i, 8) as __mmask8;
            let a = _mm512_maskz_loadu_epi64(k, dst.add(i as usize).cast());
            let b = _mm512_maskz_loadu_epi64(k, src.add(i as usize).cast());
            _mm512_mask_storeu_epi64(dst.add(i as usize).cast(), k, vop(a, b));
        }
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn colk_bits_and_avx512(dst: *mut u64, src: *const u64, nwords: u32) {
    // SAFETY: AVX-512 enabled.
    unsafe { bits_op_avx512(dst, src, nwords, |a, b| _mm512_and_si512(a, b)) };
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn colk_bits_or_avx512(dst: *mut u64, src: *const u64, nwords: u32) {
    // SAFETY: AVX-512 enabled.
    unsafe { bits_op_avx512(dst, src, nwords, |a, b| _mm512_or_si512(a, b)) };
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn colk_bits_andnot_avx512(dst: *mut u64, src: *const u64, nwords: u32) {
    // SAFETY: AVX-512 enabled.
    unsafe { bits_op_avx512(dst, src, nwords, |a, b| _mm512_andnot_si512(b, a)) };
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn colk_bits_count_avx512(a: *const u64, nwords: u32) -> u64 {
    if nwords == 0 {
        return 0;
    }
    // SAFETY: AVX-512 enabled.
    unsafe { bits_count_avx512(slice::from_raw_parts(a, nwords as usize)) }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn colk_bits_and_count_avx512(a: *const u64, b: *const u64, nwords: u32) -> u64 {
    if nwords == 0 {
        return 0;
    }
    // SAFETY: AVX-512 enabled.
    unsafe {
        bits_and_count_avx512(
            slice::from_raw_parts(a, nwords as usize),
            slice::from_raw_parts(b, nwords as usize),
        )
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn colk_bits_to_idx_avx512(
    bits: *const u64,
    nwords: u32,
    base: u32,
    idx: *mut u32,
) -> u32 {
    if nwords == 0 {
        return 0;
    }
    // SAFETY: AVX-512 enabled; `idx` has capacity for all set bits + `SIFT_COL_IDXPAD`.
    unsafe {
        bits_to_idx_avx512(
            slice::from_raw_parts(bits, nwords as usize),
            base,
            slice::from_raw_parts_mut(idx, (nwords as usize) * 64 + 16),
        ) as u32
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn colk_zone_range_avx512(
    mn: *const i64,
    mx: *const i64,
    n: u32,
    lo: i64,
    hi: i64,
    keep: *mut u64,
) {
    // SAFETY: AVX-512 enabled.
    unsafe {
        call_zone_range(mn, mx, n, lo, hi, keep, |a, b, l, h, k| {
            zone_range_avx512(a, b, l, h, k);
        });
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn colk_zone_set_avx512(
    set: *const [u64; 4],
    n: u32,
    probe: *const u64,
    keep: *mut u64,
) {
    // SAFETY: AVX-512 enabled.
    unsafe {
        let pr = _mm512_broadcast_i64x4(_mm256_loadu_si256(probe.cast()));
        let nw = n.div_ceil(64);
        for w in 0..nw {
            let mut m = 0u64;
            let mut g = 0u32;
            while g < 4 && w * 64 + g * 16 < n {
                let u = w * 64 + g * 16;
                let full = u + 16 <= n;
                let mut r = 0u64;
                for b in 0..8u32 {
                    let rem = (n as i64) - (i64::from(u) + i64::from(2 * b));
                    let k = if full {
                        0xFFu8
                    } else if rem <= 0 {
                        0u8
                    } else {
                        _bzhi_u32(0xFF, (rem.min(2) as u32) * 4) as u8
                    };
                    let v = _mm512_maskz_loadu_epi64(k, set.add((u + 2 * b) as usize).cast());
                    r |= u64::from(_mm512_test_epi64_mask(v, pr)) << (8 * b);
                }
                r |= r >> 1;
                r |= r >> 2;
                m |= _pext_u64(r, 0x1111_1111_1111_1111) << (16 * g);
                g += 1;
            }
            *keep.add(w as usize) &= m | !colk_tail(n, w);
        }
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn colk_zone_notnull_avx512(
    nnull: *const u32,
    nvals: *const u32,
    n: u32,
    keep: *mut u64,
) {
    // SAFETY: AVX-512 enabled.
    unsafe {
        call_zone_notnull(nnull, nvals, n, keep, |a, b, k| {
            zone_notnull_avx512(a, b, k)
        })
    };
}

#[inline(always)]
unsafe fn unpack16_avx512(
    g: *const u8,
    lb: &[usize; 4],
    ca: __m512i,
    cb: __m512i,
    vs: __m512i,
    vs2: __m512i,
    mask: __m512i,
    wide: bool,
) -> __m512i {
    // SAFETY: called inside AVX-512 target feature; `g` has `SIFT_COL_PAD` slack.
    unsafe {
        let mut w = _mm512_castsi128_si512(_mm_loadu_si128(g.add(lb[0]).cast()));
        w = _mm512_inserti32x4::<1>(w, _mm_loadu_si128(g.add(lb[1]).cast()));
        w = _mm512_inserti32x4::<2>(w, _mm_loadu_si128(g.add(lb[2]).cast()));
        w = _mm512_inserti32x4::<3>(w, _mm_loadu_si128(g.add(lb[3]).cast()));
        let mut v = _mm512_srlv_epi32(_mm512_shuffle_epi8(w, ca), vs);
        if wide {
            v = _mm512_or_si512(
                v,
                _mm512_sllv_epi32(_mm512_srli_epi32::<24>(_mm512_shuffle_epi8(w, cb)), vs2),
            );
        }
        _mm512_and_si512(v, mask)
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn colk_unpack_avx512(src: *const u8, bits: u32, n: u32, dst: *mut u32) {
    let wide = bits > 25;
    let lb = [
        0usize,
        ((4 * bits) >> 3) as usize,
        ((8 * bits) >> 3) as usize,
        ((12 * bits) >> 3) as usize,
    ];
    let mut ca = [0u8; 64];
    let mut cb = [0u8; 64];
    let mut sh = [0u32; 16];
    let mut sh2 = [0u32; 16];
    for j in 0..16u32 {
        let rel = ((4 * (j >> 2) * bits) & 7) + (j & 3) * bits;
        let byte = (rel >> 3) as u8;
        sh[j as usize] = rel & 7;
        sh2[j as usize] = 32 - (rel & 7);
        let base = ((j >> 2) * 16 + (j & 3) * 4) as usize;
        ca[base..base + 4].copy_from_slice(&[byte, byte + 1, byte + 2, byte + 3]);
        cb[base..base + 4].copy_from_slice(&[byte + 1, byte + 2, byte + 3, byte + 4]);
    }
    // SAFETY: AVX-512 enabled.
    unsafe {
        let va = _mm512_loadu_si512(ca.as_ptr().cast());
        let vb = _mm512_loadu_si512(cb.as_ptr().cast());
        let vs = _mm512_loadu_si512(sh.as_ptr().cast());
        let vs2 = _mm512_loadu_si512(sh2.as_ptr().cast());
        let mask = _mm512_set1_epi32(
            (if bits >= 32 {
                u32::MAX
            } else {
                (1u32 << bits) - 1
            }) as i32,
        );
        let mut i = 0u32;
        while i + 16 <= n {
            let g = src.add(((i >> 4) as usize) * 2 * (bits as usize));
            _mm512_storeu_si512(
                dst.add(i as usize).cast(),
                unpack16_avx512(g, &lb, va, vb, vs, vs2, mask, wide),
            );
            i += 16;
        }
        if i < n {
            let g = src.add(((i >> 4) as usize) * 2 * (bits as usize));
            let k = lanes_mask(n, i, 16) as __mmask16;
            _mm512_mask_storeu_epi32(
                dst.add(i as usize).cast(),
                k,
                unpack16_avx512(g, &lb, va, vb, vs, vs2, mask, wide),
            );
        }
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn colk_gather_stats_avx512(
    a: *const i64,
    idx: *const u32,
    n: u32,
    sum: *mut i64,
    mn: *mut i64,
    mx: *mut i64,
) {
    // SAFETY: AVX-512 enabled.
    unsafe {
        let mut vs = _mm512_setzero_si512();
        let mut vlo = _mm512_set1_epi64(i64::MAX);
        let mut vhi = _mm512_set1_epi64(i64::MIN);
        let mut i = 0u32;
        while i + 8 <= n {
            let vi = _mm256_loadu_si256(idx.add(i as usize).cast());
            let v = _mm512_i32gather_epi64::<8>(vi, a.cast());
            vs = _mm512_add_epi64(vs, v);
            vlo = _mm512_min_epi64(vlo, v);
            vhi = _mm512_max_epi64(vhi, v);
            i += 8;
        }
        if i < n {
            let k = lanes_mask(n, i, 8) as __mmask8;
            let vi = _mm256_maskz_loadu_epi32(k, idx.add(i as usize).cast());
            let v = _mm512_mask_i32gather_epi64::<8>(_mm512_setzero_si512(), k, vi, a.cast());
            vs = _mm512_mask_add_epi64(vs, k, vs, v);
            vlo = _mm512_mask_min_epi64(vlo, k, vlo, v);
            vhi = _mm512_mask_max_epi64(vhi, k, vhi, v);
        }
        *sum = _mm512_reduce_add_epi64(vs);
        *mn = _mm512_reduce_min_epi64(vlo);
        *mx = _mm512_reduce_max_epi64(vhi);
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn colk_bits_to_flags_avx512(bits: *const u64, n: u32, flags: *mut u8) {
    if n == 0 {
        return;
    }
    // SAFETY: AVX-512 enabled.
    unsafe {
        bits_to_flags_avx512(
            slice::from_raw_parts(bits, (n as usize).div_ceil(64)),
            n as usize,
            slice::from_raw_parts_mut(flags, (n as usize).div_ceil(64) * 64),
        );
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn colk_expand_parents_avx512(end: *const u32, np: u32, parent: *mut u32) {
    // SAFETY: AVX-512 enabled; caller allocates `SIFT_COL_PAD` trailing bytes on `parent`.
    unsafe {
        expand_parents_vec::<__m512i, 16>(
            end,
            np,
            parent,
            |p| _mm512_set1_epi32(p as i32),
            |dst, v| _mm512_storeu_si512(dst.cast(), v),
        );
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn colk_str_contains_avx512(
    out: *mut u64,
    bytes: *const c_char,
    off: *const u32,
    n: u32,
    needle: *const c_char,
    m: u32,
    fold: bool,
) {
    let ml = m as usize;
    // SAFETY: AVX-512 enabled.
    unsafe {
        str_contains_vec::<64>(
            out,
            bytes,
            off,
            n,
            needle,
            m,
            fold,
            |fb, lb, fm, lm, buf, pos| {
                let a = _mm512_or_si512(
                    _mm512_loadu_si512(buf.add(pos).cast()),
                    _mm512_set1_epi8(fm as i8),
                );
                let b = _mm512_or_si512(
                    _mm512_loadu_si512(buf.add(pos + ml - 1).cast()),
                    _mm512_set1_epi8(lm as i8),
                );
                _mm512_cmpeq_epi8_mask(a, _mm512_set1_epi8(fb as i8))
                    & _mm512_cmpeq_epi8_mask(b, _mm512_set1_epi8(lb as i8))
            },
        );
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn colk_anc_match_avx512(
    a: *const i64,
    n: u32,
    c: u64,
    xor_mask: u64,
    bmin: u64,
    bmax: u64,
    bits: *mut u64,
) {
    // SAFETY: AVX-512 enabled.
    unsafe {
        let (vc, vf, vmin, vmax) = (
            _mm512_set1_epi64(c as i64),
            _mm512_set1_epi64(xor_mask as i64),
            _mm512_set1_epi64(bmin as i64),
            _mm512_set1_epi64(bmax as i64),
        );
        let zero = _mm512_setzero_si512();
        let nw = (n as usize).div_ceil(64);
        if nw > 0 {
            slice::from_raw_parts_mut(bits, nw).fill(0);
        }
        let mut i = 0u32;
        while i + 8 <= n {
            let x = _mm512_xor_si512(_mm512_loadu_si512(a.add(i as usize).cast()), vf);
            let b = _mm512_and_si512(x, _mm512_sub_epi64(zero, x));
            let target = _mm512_add_epi64(
                _mm512_slli_epi64::<1>(_mm512_and_si512(vc, _mm512_sub_epi64(zero, b))),
                b,
            );
            let in_b = _mm512_cmpge_epu64_mask(b, vmin) & _mm512_cmple_epu64_mask(b, vmax);
            *bits.add((i >> 6) as usize) |=
                u64::from(in_b & _mm512_cmpeq_epu64_mask(x, target)) << (i & 63);
            i += 8;
        }
        for idx in i..n {
            if anc_one(*a.add(idx as usize), c, xor_mask, bmin, bmax) {
                *bits.add((idx >> 6) as usize) |= 1u64 << (idx & 63);
            }
        }
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn colk_anc_match32_avx512(
    a: *const u32,
    n: u32,
    base: u32,
    c: u32,
    bmin: u32,
    bmax: u32,
    bits: *mut u64,
) {
    // SAFETY: AVX-512 enabled.
    unsafe {
        anc_match_vec::<u32, 16>(
            a,
            n,
            bits,
            |p| {
                let z = _mm512_setzero_si512();
                let x =
                    _mm512_add_epi32(_mm512_loadu_si512(p.cast()), _mm512_set1_epi32(base as i32));
                let b = _mm512_and_si512(x, _mm512_sub_epi32(z, x));
                let eq = _mm512_cmpeq_epu32_mask(
                    _mm512_srli_epi32::<1>(_mm512_sub_epi32(x, b)),
                    _mm512_and_si512(_mm512_set1_epi32(c as i32), _mm512_sub_epi32(z, b)),
                );
                let ok = eq
                    & _mm512_cmpge_epu32_mask(b, _mm512_set1_epi32(bmin as i32))
                    & _mm512_cmple_epu32_mask(b, _mm512_set1_epi32(bmax as i32));
                u64::from(ok)
            },
            |v| anc32_one(v, base, c, bmin, bmax),
        );
    }
}

pub(crate) const COL_TABLE_AVX512: SiftColKernels = SiftColKernels {
    range: [
        cc_range_u8_avx512,
        cc_range_u16_avx512,
        cc_range_u32_avx512,
        cc_range_u64_avx512,
    ],
    lut: [colk_lut_u8_avx512, colk_lut_u16_avx512, colk_lut_u32_avx512],
    bits_and: colk_bits_and_avx512,
    bits_or: colk_bits_or_avx512,
    bits_andnot: colk_bits_andnot_avx512,
    bits_count: colk_bits_count_avx512,
    bits_and_count: colk_bits_and_count_avx512,
    bits_to_idx: colk_bits_to_idx_avx512,
    zone_range: colk_zone_range_avx512,
    zone_set: colk_zone_set_avx512,
    zone_notnull: colk_zone_notnull_avx512,
    unpack: colk_unpack_avx512,
    for_i64: [
        cc_for_i64_u8_avx512,
        cc_for_i64_u16_avx512,
        cc_for_i64_u32_avx512,
        cc_for_i64_u64_avx512,
    ],
    for_i64_sel: [
        cc_for_sel_u8_sc,
        cc_for_sel_u16_sc,
        cc_for_sel_u32_sc,
        cc_for_sel_u64_avx2,
    ],
    gather_u32: cc_gather_u32_avx512,
    int_stats: colk_int_stats_avx2,
    gather_stats: colk_gather_stats_avx512,
    f8_from_keys: cc_f8_from_keys_avx512,
    bits_to_flags: colk_bits_to_flags_avx512,
    expand_parents: colk_expand_parents_avx512,
    str_contains: colk_str_contains_avx512,
    anc_match: colk_anc_match_avx512,
    anc_match32: colk_anc_match32_avx512,
};
