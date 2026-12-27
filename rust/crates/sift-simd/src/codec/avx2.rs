//! x86_64 AVX2 chunk-codec and columnar filter kernels.

use core::arch::x86_64::{
    __m128i, __m256i, _mm_cvtsi32_si128, _mm256_add_epi64, _mm256_cvtepu8_epi64,
    _mm256_cvtepu16_epi64, _mm256_cvtepu32_epi64, _mm256_set1_epi64x,
};

use super::{
    I64StatsDelta, alp_f8_from_keys_scalar, alprd_decode_f8_scalar, bss_decode_f8_scalar,
    bss_encode_from, delta_pairs, for_i64_sel_u64_scalar, for_i64_u8_scalar, for_i64_u16_scalar,
    for_i64_u32_scalar, for_i64_u64_scalar, i64_stats_delta_scalar, prefix32_scalar,
    prefix64_scalar, stats_from, sub_base_u32_scalar,
};
use crate::blocks::{map_chunks, zip_chunks};
use crate::vec_x86::{
    load64, load128, load256, movemask64, select64, store128, store256, to_array256,
};

for_i64_kernel!(
    for_i64_u8_avx2,
    "avx2,bmi1,bmi2,popcnt",
    4,
    u8,
    _mm256_set1_epi64x,
    _mm256_add_epi64,
    store256,
    |s: &[u8; 4]| _mm256_cvtepu8_epi64(_mm_cvtsi32_si128(i32::from_le_bytes(*s))),
    for_i64_u8_scalar
);

for_i64_kernel!(
    for_i64_u16_avx2,
    "avx2,bmi1,bmi2,popcnt",
    4,
    u16,
    _mm256_set1_epi64x,
    _mm256_add_epi64,
    store256,
    |s| _mm256_cvtepu16_epi64(load64(s)),
    for_i64_u16_scalar
);

for_i64_kernel!(
    for_i64_u32_avx2,
    "avx2,bmi1,bmi2,popcnt",
    4,
    u32,
    _mm256_set1_epi64x,
    _mm256_add_epi64,
    store256,
    |s| _mm256_cvtepu32_epi64(load128(s)),
    for_i64_u32_scalar
);

for_i64_kernel!(
    for_i64_u64_avx2,
    "avx2,bmi1,bmi2,popcnt",
    4,
    u64,
    _mm256_set1_epi64x,
    _mm256_add_epi64,
    store256,
    load256,
    for_i64_u64_scalar
);

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn for_i64_sel_u64_avx2(src: &[u64], idx: &[u32], base: i64, dst: &mut [i64]) {
    use core::arch::x86_64::{
        __m128i, __m256i, _mm_loadu_si128, _mm256_add_epi64, _mm256_i32gather_epi64,
        _mm256_set1_epi64x, _mm256_storeu_si256,
    };
    let n = idx.len().min(dst.len());
    let vb = _mm256_set1_epi64x(base);
    let mut i = 0usize;
    while i + 4 <= n {
        let i0 = idx[i] as usize;
        let i1 = idx[i + 1] as usize;
        let i2 = idx[i + 2] as usize;
        let i3 = idx[i + 3] as usize;
        if i0 < src.len()
            && i1 < src.len()
            && i2 < src.len()
            && i3 < src.len()
            && (idx[i] as i32) >= 0
            && (idx[i + 1] as i32) >= 0
            && (idx[i + 2] as i32) >= 0
            && (idx[i + 3] as i32) >= 0
        {
            // SAFETY: All 4 indices were verified in-bounds of `src` and non-negative as `i32`.
            unsafe {
                let vidx = _mm_loadu_si128(idx.as_ptr().add(i).cast::<__m128i>());
                let gathered = _mm256_i32gather_epi64::<8>(src.as_ptr().cast::<i64>(), vidx);
                _mm256_storeu_si256(
                    dst.as_mut_ptr().add(i).cast::<__m256i>(),
                    _mm256_add_epi64(gathered, vb),
                );
            }
        } else {
            for k in i..i + 4 {
                dst[k] = (base as u64).wrapping_add(src[idx[k] as usize]) as i64;
            }
        }
        i += 4;
    }
    for_i64_sel_u64_scalar(src, &idx[i..n], base, &mut dst[i..n]);
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn prefix32_avx2(a: &[u32], dst: &mut [u32], first: u32, add: u32) {
    use core::arch::x86_64::{
        __m256i, _mm_shuffle_epi32, _mm256_add_epi32, _mm256_blend_epi32, _mm256_castsi256_si128,
        _mm256_inserti128_si256, _mm256_loadu_si256, _mm256_permutevar8x32_epi32,
        _mm256_set1_epi32, _mm256_setzero_si256, _mm256_slli_si256, _mm256_storeu_si256,
    };
    let n = a.len().min(dst.len());
    if n == 0 {
        return;
    }
    let vadd = _mm256_set1_epi32(add as i32);
    let zero = _mm256_setzero_si256();
    let idx7 = _mm256_set1_epi32(7);
    let mut carry = _mm256_set1_epi32(first as i32);
    let mut i = 0usize;

    while i + 8 <= n {
        // SAFETY: `i + 8 <= n` guarantees 32 bytes are valid in `a` and `dst`.
        let mut x = _mm256_add_epi32(
            unsafe { _mm256_loadu_si256(a.as_ptr().add(i).cast::<__m256i>()) },
            vadd,
        );
        if i == 0 {
            x = _mm256_blend_epi32::<0x01>(x, zero);
        }
        x = _mm256_add_epi32(x, _mm256_slli_si256::<4>(x));
        x = _mm256_add_epi32(x, _mm256_slli_si256::<8>(x));
        let lo3 = _mm_shuffle_epi32::<0xFF>(_mm256_castsi256_si128(x));
        x = _mm256_add_epi32(x, _mm256_inserti128_si256::<1>(zero, lo3));
        x = _mm256_add_epi32(x, carry);
        // SAFETY: `i + 8 <= n <= dst.len()`.
        unsafe {
            _mm256_storeu_si256(dst.as_mut_ptr().add(i).cast::<__m256i>(), x);
        }
        carry = _mm256_permutevar8x32_epi32(x, idx7);
        i += 8;
    }

    if i == 0 {
        prefix32_scalar(a, dst, first, add);
    } else if i < n {
        let next = dst[i - 1].wrapping_add(a[i]).wrapping_add(add);
        prefix32_scalar(&a[i..n], &mut dst[i..n], next, add);
    }
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn prefix64_avx2(a: &[u32], dst: &mut [i64], first: i64, add: i64) {
    use core::arch::x86_64::{
        __m128i, __m256i, _mm_loadu_si128, _mm_unpackhi_epi64, _mm256_add_epi64,
        _mm256_blend_epi32, _mm256_castsi256_si128, _mm256_cvtepu32_epi64, _mm256_inserti128_si256,
        _mm256_permute4x64_epi64, _mm256_set1_epi64x, _mm256_setzero_si256, _mm256_slli_si256,
        _mm256_storeu_si256,
    };
    let n = a.len().min(dst.len());
    if n == 0 {
        return;
    }
    let vadd = _mm256_set1_epi64x(add);
    let zero = _mm256_setzero_si256();
    let mut carry = _mm256_set1_epi64x(first);
    let mut i = 0usize;

    while i + 4 <= n {
        // SAFETY: `i + 4 <= n` guarantees 16 bytes in `a` and 32 bytes in `dst`.
        let mut x = _mm256_add_epi64(
            _mm256_cvtepu32_epi64(unsafe { _mm_loadu_si128(a.as_ptr().add(i).cast::<__m128i>()) }),
            vadd,
        );
        if i == 0 {
            x = _mm256_blend_epi32::<0x03>(x, zero);
        }
        x = _mm256_add_epi64(x, _mm256_slli_si256::<8>(x));
        let lo = _mm256_castsi256_si128(x);
        let lo1 = _mm_unpackhi_epi64(lo, lo);
        x = _mm256_add_epi64(x, _mm256_inserti128_si256::<1>(zero, lo1));
        x = _mm256_add_epi64(x, carry);
        // SAFETY: `i + 4 <= n <= dst.len()`.
        unsafe {
            _mm256_storeu_si256(dst.as_mut_ptr().add(i).cast::<__m256i>(), x);
        }
        carry = _mm256_permute4x64_epi64::<0xFF>(x);
        i += 4;
    }

    if i == 0 {
        prefix64_scalar(a, dst, first, add);
    } else if i < n {
        let next = (dst[i - 1] as u64)
            .wrapping_add(u64::from(a[i]))
            .wrapping_add(add as u64) as i64;
        prefix64_scalar(&a[i..n], &mut dst[i..n], next, add);
    }
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn max32_avx2(a: &[u32]) -> u32 {
    use core::arch::x86_64::{
        _mm_cvtsi128_si32, _mm_max_epu32, _mm_srli_si128, _mm256_castsi256_si128,
        _mm256_extracti128_si256, _mm256_max_epu32, _mm256_setzero_si256,
    };
    let (blocks, rest) = a.as_chunks::<8>();
    let vmax = blocks.iter().fold(_mm256_setzero_si256(), |m, v| {
        _mm256_max_epu32(m, load256(v))
    });
    let mut m128 = _mm_max_epu32(
        _mm256_castsi256_si128(vmax),
        _mm256_extracti128_si256::<1>(vmax),
    );
    m128 = _mm_max_epu32(m128, _mm_srli_si128::<8>(m128));
    m128 = _mm_max_epu32(m128, _mm_srli_si128::<4>(m128));
    rest.iter()
        .fold(_mm_cvtsi128_si32(m128) as u32, |m, &x| m.max(x))
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn i64_stats_delta_avx2(v: &[i64]) -> I64StatsDelta {
    use core::arch::x86_64::{
        _mm256_cmpeq_epi64, _mm256_cmpgt_epi64, _mm256_setzero_si256, _mm256_sub_epi64,
    };
    let n = v.len();
    if n <= 1 {
        return i64_stats_delta_scalar(v);
    }
    let zero = _mm256_setzero_si256();
    let mut vlo = _mm256_set1_epi64x(v[0]);
    let mut vhi = vlo;
    let mut vdlo = _mm256_set1_epi64x(i64::MAX);
    let mut vdhi = _mm256_set1_epi64x(i64::MIN);
    let mut runs = 1u32;
    let (blocks, _) = v[1..].as_chunks::<4>();
    for (block, before) in blocks.iter().zip(v.windows(4).step_by(4)) {
        let cur = load256(block);
        let prev = load256(before.first_chunk::<4>().unwrap_or(block));
        let d = _mm256_sub_epi64(cur, prev);
        vlo = select64(vlo, cur, _mm256_cmpgt_epi64(vlo, cur));
        vhi = select64(vhi, cur, _mm256_cmpgt_epi64(cur, vhi));
        vdlo = select64(vdlo, d, _mm256_cmpgt_epi64(vdlo, d));
        vdhi = select64(vdhi, d, _mm256_cmpgt_epi64(d, vdhi));
        runs += 4 - movemask64(_mm256_cmpeq_epi64(d, zero)).count_ones();
    }
    let min_of = |v| {
        to_array256::<i64, 4>(v)
            .into_iter()
            .fold(i64::MAX, i64::min)
    };
    let max_of = |v| {
        to_array256::<i64, 4>(v)
            .into_iter()
            .fold(i64::MIN, i64::max)
    };
    let mut s = I64StatsDelta {
        min: min_of(vlo),
        max: max_of(vhi),
        dmin: min_of(vdlo),
        dmax: max_of(vdhi),
        nruns: runs,
    };
    stats_from(&mut s, v, 1 + blocks.len() * 4);
    s
}

/// The low 32 bits of the 4 lanes.
#[inline]
#[target_feature(enable = "avx2")]
fn low_halves(v: __m256i) -> __m128i {
    use core::arch::x86_64::{
        _mm256_castsi256_si128, _mm256_permutevar8x32_epi32, _mm256_setr_epi32,
    };
    _mm256_castsi256_si128(_mm256_permutevar8x32_epi32(
        v,
        _mm256_setr_epi32(0, 2, 4, 6, 0, 0, 0, 0),
    ))
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn sub_base_u32_avx2(v: &[i64], base: i64, dst: &mut [u32]) {
    use core::arch::x86_64::_mm256_sub_epi64;
    let vb = _mm256_set1_epi64x(base);
    let block = |v: &[i64; 8], d: &mut [u32; 8]| {
        for (v, d) in v.as_chunks::<4>().0.iter().zip(d.as_chunks_mut::<4>().0) {
            store128(d, low_halves(_mm256_sub_epi64(load256(v), vb)));
        }
    };
    map_chunks(v, dst, block, |v, d| sub_base_u32_scalar(v, base, d));
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn delta_u32_avx2(v: &[i64], dmin: i64, dst: &mut [u32]) {
    use core::arch::x86_64::_mm256_sub_epi64;
    let n = v.len().min(dst.len());
    if n == 0 {
        return;
    }
    dst[0] = 0;
    let vd = _mm256_set1_epi64x(dmin);
    let block = |d: &mut [u32; 4], cur: &[i64; 4], prev: &[i64; 4]| {
        store128(
            d,
            low_halves(_mm256_sub_epi64(
                _mm256_sub_epi64(load256(cur), load256(prev)),
                vd,
            )),
        );
    };
    zip_chunks(
        &mut dst[1..n],
        &v[1..n],
        &v[..n - 1],
        block,
        |d, cur, prev| delta_pairs(d, cur, prev, dmin),
    );
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn bss_decode_f8_avx2(planes: &[u8], nvals: usize, k0: usize, out: &mut [f64]) {
    use core::arch::x86_64::{
        __m128i, __m256i, _mm_storeu_si128, _mm256_castsi256_si128, _mm256_extracti128_si256,
        _mm256_loadu_si256, _mm256_unpackhi_epi8, _mm256_unpackhi_epi16, _mm256_unpackhi_epi32,
        _mm256_unpacklo_epi8, _mm256_unpacklo_epi16, _mm256_unpacklo_epi32,
    };
    let n = out.len();
    let mut i = 0usize;
    while i + 32 <= n {
        // SAFETY: `i + 32 <= n` and `planes` has 8 planes of `nvals` bytes with `k0 + n <= nvals`.
        unsafe {
            let base = planes.as_ptr().add(k0 + i);
            let r0 = _mm256_loadu_si256(base.cast::<__m256i>());
            let r1 = _mm256_loadu_si256(base.add(nvals).cast::<__m256i>());
            let r2 = _mm256_loadu_si256(base.add(2 * nvals).cast::<__m256i>());
            let r3 = _mm256_loadu_si256(base.add(3 * nvals).cast::<__m256i>());
            let r4 = _mm256_loadu_si256(base.add(4 * nvals).cast::<__m256i>());
            let r5 = _mm256_loadu_si256(base.add(5 * nvals).cast::<__m256i>());
            let r6 = _mm256_loadu_si256(base.add(6 * nvals).cast::<__m256i>());
            let r7 = _mm256_loadu_si256(base.add(7 * nvals).cast::<__m256i>());

            let a0 = _mm256_unpacklo_epi8(r0, r1);
            let a1 = _mm256_unpackhi_epi8(r0, r1);
            let a2 = _mm256_unpacklo_epi8(r2, r3);
            let a3 = _mm256_unpackhi_epi8(r2, r3);
            let a4 = _mm256_unpacklo_epi8(r4, r5);
            let a5 = _mm256_unpackhi_epi8(r4, r5);
            let a6 = _mm256_unpacklo_epi8(r6, r7);
            let a7 = _mm256_unpackhi_epi8(r6, r7);

            let b0 = _mm256_unpacklo_epi16(a0, a2);
            let b1 = _mm256_unpackhi_epi16(a0, a2);
            let b2 = _mm256_unpacklo_epi16(a4, a6);
            let b3 = _mm256_unpackhi_epi16(a4, a6);
            let b4 = _mm256_unpacklo_epi16(a1, a3);
            let b5 = _mm256_unpackhi_epi16(a1, a3);
            let b6 = _mm256_unpacklo_epi16(a5, a7);
            let b7 = _mm256_unpackhi_epi16(a5, a7);

            let dst = out.as_mut_ptr().add(i);
            let pairs = [
                (0usize, _mm256_unpacklo_epi32(b0, b2)),
                (2, _mm256_unpackhi_epi32(b0, b2)),
                (4, _mm256_unpacklo_epi32(b1, b3)),
                (6, _mm256_unpackhi_epi32(b1, b3)),
                (8, _mm256_unpacklo_epi32(b4, b6)),
                (10, _mm256_unpackhi_epi32(b4, b6)),
                (12, _mm256_unpacklo_epi32(b5, b7)),
                (14, _mm256_unpackhi_epi32(b5, b7)),
            ];
            for (off, v) in pairs {
                _mm_storeu_si128(dst.add(off).cast::<__m128i>(), _mm256_castsi256_si128(v));
                _mm_storeu_si128(
                    dst.add(off + 16).cast::<__m128i>(),
                    _mm256_extracti128_si256::<1>(v),
                );
            }
        }
        i += 32;
    }
    if i < n {
        bss_decode_f8_scalar(planes, nvals, k0 + i, &mut out[i..]);
    }
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn bss_encode_f8_avx2(vals: &[f64], planes: &mut [u8]) {
    use core::arch::x86_64::{
        __m128i, __m256i, _mm_loadu_si128, _mm256_castsi128_si256, _mm256_inserti128_si256,
        _mm256_storeu_si256, _mm256_unpackhi_epi8, _mm256_unpackhi_epi32, _mm256_unpackhi_epi64,
        _mm256_unpacklo_epi8, _mm256_unpacklo_epi32, _mm256_unpacklo_epi64,
    };
    let n = vals.len();
    let (blocks, _) = vals.as_chunks::<32>();
    for (k, block) in blocks.iter().enumerate() {
        let i = k * 32;
        // SAFETY: `block` is `vals[i..i + 32]`, and the 8 planes `[b * n + i..b * n + i + 32]` are valid.
        unsafe {
            let src = block.as_ptr();
            let load2 = |off: usize| -> __m256i {
                let lo = _mm_loadu_si128(src.add(off).cast::<__m128i>());
                let hi = _mm_loadu_si128(src.add(off + 16).cast::<__m128i>());
                _mm256_inserti128_si256::<1>(_mm256_castsi128_si256(lo), hi)
            };
            let w0 = load2(0);
            let w1 = load2(2);
            let w2 = load2(4);
            let w3 = load2(6);
            let w4 = load2(8);
            let w5 = load2(10);
            let w6 = load2(12);
            let w7 = load2(14);

            let a0 = _mm256_unpacklo_epi8(w0, w1);
            let a1 = _mm256_unpackhi_epi8(w0, w1);
            let a2 = _mm256_unpacklo_epi8(w2, w3);
            let a3 = _mm256_unpackhi_epi8(w2, w3);
            let a4 = _mm256_unpacklo_epi8(w4, w5);
            let a5 = _mm256_unpackhi_epi8(w4, w5);
            let a6 = _mm256_unpacklo_epi8(w6, w7);
            let a7 = _mm256_unpackhi_epi8(w6, w7);

            let t0 = _mm256_unpacklo_epi8(a0, a1);
            let t1 = _mm256_unpackhi_epi8(a0, a1);
            let t2 = _mm256_unpacklo_epi8(a2, a3);
            let t3 = _mm256_unpackhi_epi8(a2, a3);
            let t4 = _mm256_unpacklo_epi8(a4, a5);
            let t5 = _mm256_unpackhi_epi8(a4, a5);
            let t6 = _mm256_unpacklo_epi8(a6, a7);
            let t7 = _mm256_unpackhi_epi8(a6, a7);

            let u0 = _mm256_unpacklo_epi32(t0, t2);
            let u1 = _mm256_unpackhi_epi32(t0, t2);
            let u2 = _mm256_unpacklo_epi32(t4, t6);
            let u3 = _mm256_unpackhi_epi32(t4, t6);
            let u4 = _mm256_unpacklo_epi32(t1, t3);
            let u5 = _mm256_unpackhi_epi32(t1, t3);
            let u6 = _mm256_unpacklo_epi32(t5, t7);
            let u7 = _mm256_unpackhi_epi32(t5, t7);

            let dst = planes.as_mut_ptr().add(i);
            let rows = [
                _mm256_unpacklo_epi64(u0, u2),
                _mm256_unpackhi_epi64(u0, u2),
                _mm256_unpacklo_epi64(u1, u3),
                _mm256_unpackhi_epi64(u1, u3),
                _mm256_unpacklo_epi64(u4, u6),
                _mm256_unpackhi_epi64(u4, u6),
                _mm256_unpacklo_epi64(u5, u7),
                _mm256_unpackhi_epi64(u5, u7),
            ];
            for (plane, row) in rows.into_iter().enumerate() {
                _mm256_storeu_si256(dst.add(plane * n).cast::<__m256i>(), row);
            }
        }
    }
    bss_encode_from(vals, planes, blocks.len() * 32);
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
#[allow(clippy::too_many_arguments)]
pub unsafe fn alprd_decode_f8_avx2(
    codes: &[u8],
    rights: &[u8],
    dict: &[u16; 8],
    nd: u8,
    rb: u8,
    tz: u8,
    k0: usize,
    out: &mut [f64],
) -> bool {
    use core::arch::x86_64::{
        __m256i, _mm_cvtsi32_si128, _mm256_and_si256, _mm256_castsi256_ps, _mm256_castsi256_si128,
        _mm256_cmpgt_epi32, _mm256_cvtepu32_epi64, _mm256_extracti128_si256, _mm256_loadu_si256,
        _mm256_movemask_ps, _mm256_or_si256, _mm256_permutevar8x32_epi32, _mm256_set_epi64x,
        _mm256_set1_epi32, _mm256_set1_epi64x, _mm256_setr_epi32, _mm256_sll_epi64,
        _mm256_srlv_epi32, _mm256_srlv_epi64, _mm256_storeu_si256,
    };

    let n = out.len();
    let mut i = 0usize;
    if rb <= 56 && n >= 8 {
        let mut d32 = [0u32; 8];
        for k in 0..8 {
            d32[k] = u32::from(dict[k]);
        }
        // SAFETY: `d32` has 8 u32s (32 bytes).
        let vdict = unsafe { _mm256_loadu_si256(d32.as_ptr().cast::<__m256i>()) };
        let vsh3 = _mm256_setr_epi32(0, 3, 6, 9, 12, 15, 18, 21);
        let vmask3 = _mm256_set1_epi32(7);
        let vnd_m1 = _mm256_set1_epi32(i32::from(nd) - 1);
        let rmask = if rb >= 64 { u64::MAX } else { (1u64 << rb) - 1 };
        let vrmask = _mm256_set1_epi64x(rmask as i64);
        let vrb = _mm_cvtsi32_si128(i32::from(rb));
        let vtz = _mm_cvtsi32_si128(i32::from(tz));

        let ld64 = |slice: &[u8], off: usize| -> u64 {
            let mut b = [0u8; 8];
            b.copy_from_slice(&slice[off..off + 8]);
            u64::from_le_bytes(b)
        };

        while i + 8 <= n {
            let row = (k0 + i) as u64;
            let cbit = row * 3;
            let last_rbyte = (((row + 7) * u64::from(rb)) >> 3) as usize;
            if ((cbit >> 3) as usize) + 8 > codes.len() || last_rbyte + 8 > rights.len() {
                break;
            }
            let cword = (ld64(codes, (cbit >> 3) as usize) >> (cbit & 7)) as u32;
            let vcodes = _mm256_and_si256(
                _mm256_srlv_epi32(_mm256_set1_epi32(cword as i32), vsh3),
                vmask3,
            );
            if nd < 8
                && _mm256_movemask_ps(_mm256_castsi256_ps(_mm256_cmpgt_epi32(vcodes, vnd_m1))) != 0
            {
                return false;
            }
            let vleft32 = _mm256_permutevar8x32_epi32(vdict, vcodes);
            for g in 0..2usize {
                let b0 = (row + (g as u64) * 4) * u64::from(rb);
                let b1 = (row + (g as u64) * 4 + 1) * u64::from(rb);
                let b2 = (row + (g as u64) * 4 + 2) * u64::from(rb);
                let b3 = (row + (g as u64) * 4 + 3) * u64::from(rb);
                let vraw = _mm256_set_epi64x(
                    ld64(rights, (b3 >> 3) as usize) as i64,
                    ld64(rights, (b2 >> 3) as usize) as i64,
                    ld64(rights, (b1 >> 3) as usize) as i64,
                    ld64(rights, (b0 >> 3) as usize) as i64,
                );
                let vsh = _mm256_set_epi64x(
                    (b3 & 7) as i64,
                    (b2 & 7) as i64,
                    (b1 & 7) as i64,
                    (b0 & 7) as i64,
                );
                let vr = _mm256_and_si256(_mm256_srlv_epi64(vraw, vsh), vrmask);
                let vl4 = if g == 0 {
                    _mm256_castsi256_si128(vleft32)
                } else {
                    _mm256_extracti128_si256::<1>(vleft32)
                };
                let vl = _mm256_sll_epi64(_mm256_cvtepu32_epi64(vl4), vrb);
                let val = _mm256_sll_epi64(_mm256_or_si256(vl, vr), vtz);
                // SAFETY: `i + g * 4 + 4 <= i + 8 <= n == out.len()`.
                unsafe {
                    _mm256_storeu_si256(out.as_mut_ptr().add(i + g * 4).cast::<__m256i>(), val);
                }
            }
            i += 8;
        }
    }
    if i < n {
        return alprd_decode_f8_scalar(codes, rights, dict, nd, rb, tz, k0 + i, &mut out[i..]);
    }
    true
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn alp_f8_from_keys_avx2(a: &mut [i64]) {
    use core::arch::x86_64::{
        _mm256_cmpgt_epi64, _mm256_setzero_si256, _mm256_srli_epi64, _mm256_xor_si256,
    };
    let zero = _mm256_setzero_si256();
    let (blocks, rest) = a.as_chunks_mut::<4>();
    for block in blocks {
        let k = load256(block);
        let xor_mask = _mm256_srli_epi64::<1>(_mm256_cmpgt_epi64(zero, k));
        store256(block, _mm256_xor_si256(k, xor_mask));
    }
    alp_f8_from_keys_scalar(rest);
}
