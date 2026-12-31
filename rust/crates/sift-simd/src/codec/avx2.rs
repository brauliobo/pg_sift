//! x86_64 AVX2 chunk-codec and columnar filter kernels.

use core::arch::x86_64::{
    __m128i, __m256i, _mm_cvtsi32_si128, _mm256_add_epi64, _mm256_cvtepu8_epi64, _mm256_cvtepu16_epi64,
    _mm256_cvtepu32_epi64, _mm256_set1_epi64x,
};

use super::{
    I64StatsDelta, alp_f8_from_keys_scalar, alprd_decode_f8_scalar, bss_decode_f8_scalar, bss_encode_from, delta_pairs,
    for_i64_sel_u64_scalar, for_i64_u8_scalar, for_i64_u16_scalar, for_i64_u32_scalar, for_i64_u64_scalar,
    i64_stats_delta_scalar, prefix32_scalar, prefix64_scalar, stats_from, sub_base_u32_scalar,
};
use crate::blocks::{map_chunks, zip_chunks};
use crate::vec_x86::{
    gather64_4_checked, load64, load128, load256, movemask64, select64, store128, store256, to_array256,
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
pub fn for_i64_sel_u64_avx2(src: &[u64], idx: &[u32], base: i64, dst: &mut [i64]) {
    let vb = _mm256_set1_epi64x(base);
    let block = |ib: &[u32; 4], db: &mut [i64; 4]| {
        if let Some(gathered) = gather64_4_checked(src, *ib) {
            store256(db, _mm256_add_epi64(gathered, vb));
        } else {
            for (d, &ix) in db.iter_mut().zip(ib) {
                *d = (base as u64).wrapping_add(src[ix as usize]) as i64;
            }
        }
    };
    map_chunks(idx, dst, block, |ir, dr| for_i64_sel_u64_scalar(src, ir, base, dr));
}

#[inline(always)]
fn prefix_blocks<T: Copy, const L: usize>(
    a: &[u32],
    dst: &mut [T],
    mut first_block: impl FnMut(&[u32; L], &mut [T; L]) -> __m256i,
    mut next_block: impl FnMut(&[u32; L], &mut [T; L], __m256i) -> __m256i,
    tail: impl FnOnce(&[u32], &mut [T], Option<T>),
) {
    let n = a.len().min(dst.len());
    if n == 0 {
        return;
    }
    let (ab, ar) = a[..n].as_chunks::<L>();
    let (db, dr) = dst[..n].as_chunks_mut::<L>();
    let (Some((a0, ab_rest)), Some((d0, db_rest))) = (ab.split_first(), db.split_first_mut()) else {
        tail(a, dst, None);
        return;
    };
    let mut carry = first_block(a0, d0);
    for (sb, ob) in ab_rest.iter().zip(db_rest.iter_mut()) {
        carry = next_block(sb, ob, carry);
    }
    if !ar.is_empty() {
        tail(ar, dr, Some(db_rest.last().map_or(d0[L - 1], |b| b[L - 1])));
    }
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn prefix32_avx2(a: &[u32], dst: &mut [u32], first: u32, add: u32) {
    use core::arch::x86_64::{
        _mm_shuffle_epi32, _mm256_add_epi32, _mm256_blend_epi32, _mm256_castsi256_si128, _mm256_inserti128_si256,
        _mm256_permutevar8x32_epi32, _mm256_set1_epi32, _mm256_setzero_si256, _mm256_slli_si256,
    };
    let (vadd, zero, idx7) = (_mm256_set1_epi32(add as i32), _mm256_setzero_si256(), _mm256_set1_epi32(7));
    let step = |mut x: __m256i, carry: __m256i, d: &mut [u32; 8]| -> __m256i {
        x = _mm256_add_epi32(x, _mm256_slli_si256::<4>(x));
        x = _mm256_add_epi32(x, _mm256_slli_si256::<8>(x));
        let lo3 = _mm_shuffle_epi32::<0xFF>(_mm256_castsi256_si128(x));
        let out = _mm256_add_epi32(_mm256_add_epi32(x, _mm256_inserti128_si256::<1>(zero, lo3)), carry);
        store256(d, out);
        _mm256_permutevar8x32_epi32(out, idx7)
    };
    prefix_blocks::<u32, 8>(
        a,
        dst,
        |a0, d0| {
            step(
                _mm256_blend_epi32::<0x01>(_mm256_add_epi32(load256(a0), vadd), zero),
                _mm256_set1_epi32(first as i32),
                d0,
            )
        },
        |sb, ob, carry| step(_mm256_add_epi32(load256(sb), vadd), carry, ob),
        |ar, dr, prev| {
            let f = prev.map_or(first, |last| last.wrapping_add(ar[0]).wrapping_add(add));
            prefix32_scalar(ar, dr, f, add);
        },
    );
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn prefix64_avx2(a: &[u32], dst: &mut [i64], first: i64, add: i64) {
    use core::arch::x86_64::{
        _mm_unpackhi_epi64, _mm256_blend_epi32, _mm256_castsi256_si128, _mm256_inserti128_si256,
        _mm256_permute4x64_epi64, _mm256_setzero_si256, _mm256_slli_si256,
    };
    let (vadd, zero) = (_mm256_set1_epi64x(add), _mm256_setzero_si256());
    let step = |mut x: __m256i, carry: __m256i, d: &mut [i64; 4]| -> __m256i {
        x = _mm256_add_epi64(x, _mm256_slli_si256::<8>(x));
        let lo = _mm256_castsi256_si128(x);
        let out = _mm256_add_epi64(
            _mm256_add_epi64(x, _mm256_inserti128_si256::<1>(zero, _mm_unpackhi_epi64(lo, lo))),
            carry,
        );
        store256(d, out);
        _mm256_permute4x64_epi64::<0xFF>(out)
    };
    prefix_blocks::<i64, 4>(
        a,
        dst,
        |a0, d0| {
            let x0 = _mm256_blend_epi32::<0x03>(_mm256_add_epi64(_mm256_cvtepu32_epi64(load128(a0)), vadd), zero);
            step(x0, _mm256_set1_epi64x(first), d0)
        },
        |sb, ob, carry| step(_mm256_add_epi64(_mm256_cvtepu32_epi64(load128(sb)), vadd), carry, ob),
        |ar, dr, prev| {
            let f =
                prev.map_or(first, |last| (last as u64).wrapping_add(u64::from(ar[0])).wrapping_add(add as u64) as i64);
            prefix64_scalar(ar, dr, f, add);
        },
    );
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn max32_avx2(a: &[u32]) -> u32 {
    use core::arch::x86_64::{
        _mm_cvtsi128_si32, _mm_max_epu32, _mm_srli_si128, _mm256_castsi256_si128, _mm256_extracti128_si256,
        _mm256_max_epu32, _mm256_setzero_si256,
    };
    let (blocks, rest) = a.as_chunks::<8>();
    let vmax = blocks.iter().fold(_mm256_setzero_si256(), |m, v| _mm256_max_epu32(m, load256(v)));
    let mut m128 = _mm_max_epu32(_mm256_castsi256_si128(vmax), _mm256_extracti128_si256::<1>(vmax));
    m128 = _mm_max_epu32(m128, _mm_srli_si128::<8>(m128));
    m128 = _mm_max_epu32(m128, _mm_srli_si128::<4>(m128));
    rest.iter().fold(_mm_cvtsi128_si32(m128) as u32, |m, &x| m.max(x))
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn i64_stats_delta_avx2(v: &[i64]) -> I64StatsDelta {
    use core::arch::x86_64::{_mm256_cmpeq_epi64, _mm256_cmpgt_epi64, _mm256_setzero_si256, _mm256_sub_epi64};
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
    let min_of = |v| to_array256::<i64, 4>(v).into_iter().fold(i64::MAX, i64::min);
    let max_of = |v| to_array256::<i64, 4>(v).into_iter().fold(i64::MIN, i64::max);
    let mut s =
        I64StatsDelta { min: min_of(vlo), max: max_of(vhi), dmin: min_of(vdlo), dmax: max_of(vdhi), nruns: runs };
    stats_from(&mut s, v, 1 + blocks.len() * 4);
    s
}

/// The low 32 bits of the 4 lanes.
#[inline]
#[target_feature(enable = "avx2")]
fn low_halves(v: __m256i) -> __m128i {
    use core::arch::x86_64::{_mm256_castsi256_si128, _mm256_permutevar8x32_epi32, _mm256_setr_epi32};
    _mm256_castsi256_si128(_mm256_permutevar8x32_epi32(v, _mm256_setr_epi32(0, 2, 4, 6, 0, 0, 0, 0)))
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn sub_base_u32_avx2(v: &[i64], base: i64, dst: &mut [u32]) {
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
pub fn delta_u32_avx2(v: &[i64], dmin: i64, dst: &mut [u32]) {
    use core::arch::x86_64::_mm256_sub_epi64;
    let n = v.len().min(dst.len());
    if n == 0 {
        return;
    }
    dst[0] = 0;
    let vd = _mm256_set1_epi64x(dmin);
    let block = |d: &mut [u32; 4], cur: &[i64; 4], prev: &[i64; 4]| {
        store128(d, low_halves(_mm256_sub_epi64(_mm256_sub_epi64(load256(cur), load256(prev)), vd)));
    };
    zip_chunks(&mut dst[1..n], &v[1..n], &v[..n - 1], block, |d, cur, prev| delta_pairs(d, cur, prev, dmin));
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn bss_decode_f8_avx2(planes: &[u8], nvals: usize, k0: usize, out: &mut [f64]) {
    use core::arch::x86_64::{
        _mm256_castsi256_si128, _mm256_extracti128_si256, _mm256_unpackhi_epi8, _mm256_unpackhi_epi16,
        _mm256_unpackhi_epi32, _mm256_unpacklo_epi8, _mm256_unpacklo_epi16, _mm256_unpacklo_epi32,
    };
    let (out_blocks, out_rest) = out.as_chunks_mut::<32>();
    let done = out_blocks.len() * 32;
    if done > 0 && k0 + done <= nvals && planes.len() >= 8 * nvals {
        let (p0, r) = planes.split_at(nvals);
        let (p1, r) = r.split_at(nvals);
        let (p2, r) = r.split_at(nvals);
        let (p3, r) = r.split_at(nvals);
        let (p4, r) = r.split_at(nvals);
        let (p5, r) = r.split_at(nvals);
        let (p6, r) = r.split_at(nvals);
        let p7 = &r[..nvals];
        let [c0, c1, c2, c3, c4, c5, c6, c7] =
            [p0, p1, p2, p3, p4, p5, p6, p7].map(|p| p[k0..k0 + done].as_chunks::<32>().0);
        for (bi, dst_block) in out_blocks.iter_mut().enumerate() {
            let (r0, r1, r2, r3) = (load256(&c0[bi]), load256(&c1[bi]), load256(&c2[bi]), load256(&c3[bi]));
            let (r4, r5, r6, r7) = (load256(&c4[bi]), load256(&c5[bi]), load256(&c6[bi]), load256(&c7[bi]));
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

            let dst2 = dst_block.as_chunks_mut::<2>().0;
            let pairs = [
                _mm256_unpacklo_epi32(b0, b2),
                _mm256_unpackhi_epi32(b0, b2),
                _mm256_unpacklo_epi32(b1, b3),
                _mm256_unpackhi_epi32(b1, b3),
                _mm256_unpacklo_epi32(b4, b6),
                _mm256_unpackhi_epi32(b4, b6),
                _mm256_unpacklo_epi32(b5, b7),
                _mm256_unpackhi_epi32(b5, b7),
            ];
            for (j, v) in pairs.into_iter().enumerate() {
                store128(&mut dst2[j], _mm256_castsi256_si128(v));
                store128(&mut dst2[j + 8], _mm256_extracti128_si256::<1>(v));
            }
        }
        if !out_rest.is_empty() {
            bss_decode_f8_scalar(planes, nvals, k0 + done, out_rest);
        }
    } else {
        bss_decode_f8_scalar(planes, nvals, k0, out);
    }
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn bss_encode_f8_avx2(vals: &[f64], planes: &mut [u8]) {
    use core::arch::x86_64::{
        _mm256_castsi128_si256, _mm256_inserti128_si256, _mm256_unpackhi_epi8, _mm256_unpackhi_epi32,
        _mm256_unpackhi_epi64, _mm256_unpacklo_epi8, _mm256_unpacklo_epi32, _mm256_unpacklo_epi64,
    };
    let n = vals.len();
    let (blocks, _) = vals.as_chunks::<32>();
    let done = blocks.len() * 32;
    if done == 0 || planes.len() < 8 * n {
        bss_encode_from(vals, planes, 0);
        return;
    }
    let (p0, r) = planes.split_at_mut(n);
    let (p1, r) = r.split_at_mut(n);
    let (p2, r) = r.split_at_mut(n);
    let (p3, r) = r.split_at_mut(n);
    let (p4, r) = r.split_at_mut(n);
    let (p5, r) = r.split_at_mut(n);
    let (p6, r) = r.split_at_mut(n);
    let p7 = &mut r[..n];
    let p_chunks = [p0, p1, p2, p3, p4, p5, p6, p7].map(|p| p.as_chunks_mut::<32>().0);
    for (k, block) in blocks.iter().enumerate() {
        let src2 = block.as_chunks::<2>().0;
        let load2 =
            |j: usize| _mm256_inserti128_si256::<1>(_mm256_castsi128_si256(load128(&src2[j])), load128(&src2[j + 8]));
        let [w0, w1, w2, w3, w4, w5, w6, w7] = core::array::from_fn(load2);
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
            store256(&mut p_chunks[plane][k], row);
        }
    }
    bss_encode_from(vals, planes, done);
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn alprd_decode_f8_avx2(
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
        _mm_cvtsi32_si128, _mm256_and_si256, _mm256_castsi256_ps, _mm256_castsi256_si128, _mm256_cmpgt_epi32,
        _mm256_extracti128_si256, _mm256_movemask_ps, _mm256_or_si256, _mm256_permutevar8x32_epi32, _mm256_set_epi64x,
        _mm256_set1_epi32, _mm256_setr_epi32, _mm256_sll_epi64, _mm256_srlv_epi32, _mm256_srlv_epi64,
    };

    let n = out.len();
    let mut i = 0usize;
    if rb <= 56 && n >= 8 {
        let d32 = dict.map(u32::from);
        let vdict = load256(&d32);
        let vsh3 = _mm256_setr_epi32(0, 3, 6, 9, 12, 15, 18, 21);
        let vmask3 = _mm256_set1_epi32(7);
        let vnd_m1 = _mm256_set1_epi32(i32::from(nd) - 1);
        let rmask = if rb >= 64 { u64::MAX } else { (1u64 << rb) - 1 };
        let vrmask = _mm256_set1_epi64x(rmask as i64);
        let vrb = _mm_cvtsi32_si128(i32::from(rb));
        let vtz = _mm_cvtsi32_si128(i32::from(tz));
        let ld64 =
            |slice: &[u8], off: usize| -> u64 { u64::from_le_bytes(slice[off..off + 8].try_into().unwrap_or([0; 8])) };

        for out8 in out.as_chunks_mut::<8>().0 {
            let row = (k0 + i) as u64;
            let cbit = row * 3;
            let last_rbyte = (((row + 7) * u64::from(rb)) >> 3) as usize;
            if ((cbit >> 3) as usize) + 8 > codes.len() || last_rbyte + 8 > rights.len() {
                break;
            }
            let cword = (ld64(codes, (cbit >> 3) as usize) >> (cbit & 7)) as u32;
            let vcodes = _mm256_and_si256(_mm256_srlv_epi32(_mm256_set1_epi32(cword as i32), vsh3), vmask3);
            if nd < 8 && _mm256_movemask_ps(_mm256_castsi256_ps(_mm256_cmpgt_epi32(vcodes, vnd_m1))) != 0 {
                return false;
            }
            let vleft32 = _mm256_permutevar8x32_epi32(vdict, vcodes);
            let out4 = out8.as_chunks_mut::<4>().0;
            for (g, dst4) in out4.iter_mut().enumerate() {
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
                let vsh = _mm256_set_epi64x((b3 & 7) as i64, (b2 & 7) as i64, (b1 & 7) as i64, (b0 & 7) as i64);
                let vr = _mm256_and_si256(_mm256_srlv_epi64(vraw, vsh), vrmask);
                let vl4 = if g == 0 { _mm256_castsi256_si128(vleft32) } else { _mm256_extracti128_si256::<1>(vleft32) };
                let vl = _mm256_sll_epi64(_mm256_cvtepu32_epi64(vl4), vrb);
                store256(dst4, _mm256_sll_epi64(_mm256_or_si256(vl, vr), vtz));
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
pub fn alp_f8_from_keys_avx2(a: &mut [i64]) {
    use core::arch::x86_64::{_mm256_cmpgt_epi64, _mm256_setzero_si256, _mm256_srli_epi64, _mm256_xor_si256};
    let zero = _mm256_setzero_si256();
    let (blocks, rest) = a.as_chunks_mut::<4>();
    for block in blocks {
        let k = load256(block);
        let xor_mask = _mm256_srli_epi64::<1>(_mm256_cmpgt_epi64(zero, k));
        store256(block, _mm256_xor_si256(k, xor_mask));
    }
    alp_f8_from_keys_scalar(rest);
}
