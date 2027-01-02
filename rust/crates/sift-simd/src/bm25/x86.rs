//! x86_64 AVX2 and AVX-512 BM25 kernels.

use super::tf::{ESCAPE_BASE, EXPAND, TfRun, bits_of};
use super::{ExpandPdep, bmw128_ub_scalar, nbits64, om_scan_from, tids_below_scalar, ub_accum_scalar};
use crate::blocks::map_chunks;
use crate::vec_x86::{
    load64, load128, load256, load256f, load512, load512f, store128, store256, store256f, store512f, sum_chunks,
    to_array256,
};

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn bmw128_ub_avx2(arr: &[[u8; 4]], k1_1mb: f32, k1_b_inv: f32, w_scale: f32) -> f32 {
    use core::arch::x86_64::{
        _CMP_GT_OQ, _mm_cvtss_f32, _mm_max_ps, _mm_max_ss, _mm_movehl_ps, _mm_shuffle_ps, _mm256_add_ps,
        _mm256_and_si256, _mm256_blendv_ps, _mm256_castps256_ps128, _mm256_cmp_ps, _mm256_cvtepi32_ps, _mm256_div_ps,
        _mm256_extractf128_ps, _mm256_max_ps, _mm256_mul_ps, _mm256_set1_epi32, _mm256_set1_ps, _mm256_setzero_ps,
        _mm256_srli_epi32,
    };
    let (blocks, rest) = arr.as_chunks::<8>();
    let vff = _mm256_set1_epi32(0xFF);
    let vk1_1mb = _mm256_set1_ps(k1_1mb);
    let vk1_b_inv = _mm256_set1_ps(k1_b_inv);
    let vw = _mm256_set1_ps(w_scale);
    let vzero = _mm256_setzero_ps();
    let mut vbest = vzero;

    for b in blocks {
        let raw = load256(b);
        let tf = _mm256_cvtepi32_ps(_mm256_and_si256(raw, vff));
        let dl = _mm256_cvtepi32_ps(_mm256_srli_epi32::<16>(raw));
        let denom = _mm256_add_ps(_mm256_add_ps(tf, vk1_1mb), _mm256_mul_ps(vk1_b_inv, dl));
        let s = _mm256_blendv_ps(
            vw,
            _mm256_div_ps(_mm256_mul_ps(vw, tf), denom),
            _mm256_cmp_ps::<_CMP_GT_OQ>(denom, vzero),
        );
        vbest = _mm256_max_ps(s, vbest);
    }
    let m4 = _mm_max_ps(_mm256_castps256_ps128(vbest), _mm256_extractf128_ps::<1>(vbest));
    let m2 = _mm_max_ps(m4, _mm_movehl_ps(m4, m4));
    let best = _mm_cvtss_f32(_mm_max_ss(m2, _mm_shuffle_ps::<1>(m2, m2)));
    let tail = bmw128_ub_scalar(rest, k1_1mb, k1_b_inv, w_scale);
    if tail > best { tail } else { best }
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn tids_below_avx2(tids: &[u64], lim: u64) -> u32 {
    use core::arch::x86_64::{
        _mm256_cmpgt_epi64, _mm256_set1_epi64x, _mm256_setzero_si256, _mm256_sub_epi64, _mm256_xor_si256,
    };
    let (blocks, rest) = tids.as_chunks::<4>();
    let bias = _mm256_set1_epi64x(i64::MIN);
    let vlim = _mm256_xor_si256(_mm256_set1_epi64x(lim as i64), bias);
    let mut acc = _mm256_setzero_si256();
    for v in blocks {
        acc = _mm256_sub_epi64(acc, _mm256_cmpgt_epi64(vlim, _mm256_xor_si256(load256(v), bias)));
    }
    let c = to_array256::<u64, 4>(acc).into_iter().fold(0u64, u64::wrapping_add) as u32;
    c + tids_below_scalar(rest, lim)
}

/// # Safety
/// Caller must ensure the required AVX-512, AVX2, BMI1, BMI2, and POPCNT features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub fn tids_below_avx512(tids: &[u64], lim: u64) -> u32 {
    use core::arch::x86_64::{_mm512_cmplt_epu64_mask, _mm512_set1_epi64};
    let vlim = _mm512_set1_epi64(lim as i64);
    let block = |v: &[u64; 8]| _mm512_cmplt_epu64_mask(load512(v), vlim).count_ones();
    sum_chunks(tids, block, |rest| tids_below_scalar(rest, lim))
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn om_scan_avx2(om: &[u64]) -> (u32, u32) {
    use core::arch::x86_64::_mm256_testz_si256;
    let (blocks, rest) = om.as_chunks::<4>();
    let (mut c, mut hi) = (0u32, 1u32);
    for (bi, block) in blocks.iter().enumerate() {
        let v = load256(block);
        if _mm256_testz_si256(v, v) == 0 {
            let base = (bi * 4) as u32;
            for (j, &w) in block.iter().enumerate() {
                if w != 0 {
                    let top = ((base + j as u32) & 7) * 64 + nbits64(w);
                    c += w.count_ones();
                    hi = hi.max(top);
                }
            }
        }
    }
    om_scan_from(rest, blocks.len() * 4, c, hi)
}

/// # Safety
/// Caller must ensure the required AVX-512, AVX2, BMI1, BMI2, and POPCNT features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt")]
pub fn om_scan_avx512(om: &[u64]) -> (u32, u32) {
    use core::arch::x86_64::{
        _mm512_add_epi64, _mm512_popcnt_epi64, _mm512_reduce_add_epi64, _mm512_setzero_si512, _mm512_test_epi64_mask,
    };
    let (blocks, rest) = om.as_chunks::<8>();
    let mut acc = _mm512_setzero_si512();
    let mut hi = 1u32;
    for block in blocks {
        let v = load512(block);
        let nz = u32::from(_mm512_test_epi64_mask(v, v));
        if nz != 0 {
            acc = _mm512_add_epi64(acc, _mm512_popcnt_epi64(v));
            let top_w = 31u32 - nz.leading_zeros();
            let top = top_w * 64 + nbits64(block[top_w as usize]);
            hi = hi.max(top);
        }
    }
    om_scan_from(rest, blocks.len() * 8, _mm512_reduce_add_epi64(acc) as u32, hi)
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn ub_accum_avx2(ub: &mut [f32], bounds: &[u8], w: f32) {
    use core::arch::x86_64::{_mm256_add_ps, _mm256_cvtepi32_ps, _mm256_cvtepu8_epi32, _mm256_mul_ps, _mm256_set1_ps};
    let vw = _mm256_set1_ps(w);
    let block = |bp: &[u8; 8], u: &mut [f32; 8]| {
        let b = _mm256_cvtepi32_ps(_mm256_cvtepu8_epi32(load64(bp)));
        store256f(u, _mm256_add_ps(load256f(u), _mm256_mul_ps(vw, b)));
    };
    map_chunks(bounds, ub, block, |bp, u| ub_accum_scalar(u, bp, w));
}

/// # Safety
/// Caller must ensure the required AVX-512, AVX2, BMI1, BMI2, and POPCNT features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub fn ub_accum_avx512(ub: &mut [f32], bounds: &[u8], w: f32) {
    use core::arch::x86_64::{_mm512_add_ps, _mm512_cvtepi32_ps, _mm512_cvtepu8_epi32, _mm512_mul_ps, _mm512_set1_ps};
    let vw = _mm512_set1_ps(w);
    let block = |bp: &[u8; 16], u: &mut [f32; 16]| {
        let b = _mm512_cvtepi32_ps(_mm512_cvtepu8_epi32(load128(bp)));
        store512f(u, _mm512_add_ps(load512f(u), _mm512_mul_ps(vw, b)));
    };
    map_chunks(bounds, ub, block, |bp, u| ub_accum_scalar(u, bp, w));
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn expand_pdep_avx2(dst: &mut [u64], input: &ExpandPdep<'_>) -> u32 {
    use core::arch::x86_64::_pdep_u64;
    let nw = dst.len().min(input.mask.len()).min(input.base.len());
    let start = (input.pos >> 6) as usize;
    let mut rb_iter = input.rankbits.get(start..).unwrap_or(&[]).iter();
    let mut cur = rb_iter.next().copied().unwrap_or(0);
    let mut sh = input.pos & 63;
    let mut left = 0u32;
    for ((o, &m), &b) in dst[..nw].iter_mut().zip(&input.mask[..nw]).zip(&input.base[..nw]) {
        let n = b.count_ones();
        let mut bits = cur >> sh;
        let next_sh = sh + n;
        if next_sh >= 64 {
            let next = rb_iter.next().copied().unwrap_or(0);
            bits |= (next << (63 - sh)) << 1;
            cur = next;
            sh = next_sh - 64;
        } else {
            sh = next_sh;
        }
        let v = m & _pdep_u64(bits, b);
        *o = v;
        left += v.count_ones();
    }
    left
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn and_wide_avx2(dst: &mut [u8], a: &[u8], b: &[u8]) -> bool {
    use core::arch::x86_64::{
        _mm_and_si128, _mm256_and_si256, _mm256_castsi128_si256, _mm256_or_si256, _mm256_setzero_si256,
        _mm256_testz_si256,
    };
    let n = dst.len().min(a.len()).min(b.len());
    let (d32, dr) = dst[..n].as_chunks_mut::<32>();
    let (a32, ar) = a[..n].as_chunks::<32>();
    let (b32, br) = b[..n].as_chunks::<32>();
    let mut acc = _mm256_setzero_si256();
    for ((d, a), b) in d32.iter_mut().zip(a32).zip(b32) {
        let x = _mm256_and_si256(load256(a), load256(b));
        store256(d, x);
        acc = _mm256_or_si256(acc, x);
    }
    let (d16, dr) = dr.as_chunks_mut::<16>();
    let (a16, ar) = ar.as_chunks::<16>();
    let (b16, br) = br.as_chunks::<16>();
    if let (Some(d), Some(a), Some(b)) = (d16.first_mut(), a16.first(), b16.first()) {
        let x = _mm_and_si128(load128(a), load128(b));
        store128(d, x);
        acc = _mm256_or_si256(acc, _mm256_castsi128_si256(x));
    }
    let mut t = 0u64;
    let (d8, dr) = dr.as_chunks_mut::<8>();
    let (a8, ar) = ar.as_chunks::<8>();
    let (b8, br) = br.as_chunks::<8>();
    if let (Some(d), Some(a), Some(b)) = (d8.first_mut(), a8.first(), b8.first()) {
        t = u64::from_le_bytes(*a) & u64::from_le_bytes(*b);
        *d = t.to_le_bytes();
    }
    if !dr.is_empty() {
        for ((d, &a), &b) in dr.iter_mut().zip(ar).zip(br) {
            let x = a & b;
            *d = x;
            t |= u64::from(x);
        }
    }
    _mm256_testz_si256(acc, acc) == 0 || t != 0
}

/// 64 nibbles, a byte each, plus [`NIBBLE_BASE`](super::tf::NIBBLE_BASE). `odd` skips the first one.
#[inline]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
fn nibbles64_avx2(bytes: &[u8; 40], odd: bool) -> [core::arch::x86_64::__m256i; 2] {
    use core::arch::x86_64::*;
    let two = _mm256_set1_epi8(2);
    let lo = _mm256_set1_epi16(0x0F0F);
    let mut x = load256(bytes.first_chunk::<32>().unwrap_or(&[0; 32]));
    if odd {
        let next = load256(bytes.last_chunk::<32>().unwrap_or(&[0; 32]));
        x = _mm256_or_si256(_mm256_srli_epi64::<4>(x), _mm256_slli_epi64::<60>(next));
    }
    let w0 = _mm256_cvtepu8_epi16(_mm256_castsi256_si128(x));
    let w1 = _mm256_cvtepu8_epi16(_mm256_extracti128_si256::<1>(x));
    [
        _mm256_add_epi8(_mm256_and_si256(_mm256_or_si256(w0, _mm256_slli_epi16::<4>(w0)), lo), two),
        _mm256_add_epi8(_mm256_and_si256(_mm256_or_si256(w1, _mm256_slli_epi16::<4>(w1)), lo), two),
    ]
}

/// See [`tf_decode_scalar`](super::tf_decode_scalar).
///
/// # Safety
/// The pointers of the run are what its fields say, and the CPU has the enabled features.
#[inline]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn tf_decode_avx2(run: TfRun) {
    let TfRun { frequencies, ones, nibbles, escapes, position, count } = run;
    use core::arch::x86_64::*;
    // SAFETY: the caller passes a valid position, pads the streams and leaves room for whole blocks.
    unsafe {
        let at = &mut *position;
        let total = count as usize;
        let freqs = core::slice::from_raw_parts_mut(frequencies, total.next_multiple_of(64));
        let ones = core::slice::from_raw_parts(ones, (at.rank as usize + total).div_ceil(8) + super::tf::TF_PAD);
        let one = _mm_set1_epi8(1);
        let x17 = _mm_set1_epi8(17);
        let mut nibs = [0u8; 64 + 16];
        for (blk, out) in freqs.chunks_exact_mut(64).enumerate() {
            let i = (blk * 64) as u32;
            let rank = at.rank as usize + i as usize;
            let word = ones[rank / 8..].first_chunk::<9>().unwrap_or(&[0; 9]);
            let bits = _bzhi_u64(bits_of(word, rank % 8), (count - i).min(64));
            if bits == 0 {
                out.fill(1);
                continue;
            }
            let [low, high] = nibbles64_avx2(&*nibbles.add(at.nibble as usize / 2).cast(), at.nibble % 2 != 0);
            let (n0, n1) = nibs.split_at_mut(32);
            if let (Some(a), Some(b)) = (n0.first_chunk_mut::<32>(), n1.first_chunk_mut::<32>()) {
                store256(a, low);
                store256(b, high);
            }
            at.nibble += _popcnt64(bits as i64) as u32;
            let mut k = 0usize;
            for j in (0..64).step_by(8) {
                let b = ((bits >> j) & 0xFF) as u32;
                let nib_chunk = nibs[k..].first_chunk::<16>().unwrap_or(&[0; 16]);
                let v = _mm_max_epu8(_mm_shuffle_epi8(load128(nib_chunk), load64(&EXPAND[b as usize])), one);
                _mm_storel_epi64(out[j..].as_mut_ptr().cast(), v);
                k += b.count_ones() as usize;
                let mut em = (_mm_movemask_epi8(_mm_cmpeq_epi8(v, x17)) as u32) & b;
                while em != 0 {
                    let eidx = at.escape as usize;
                    at.escape += 1;
                    out[j + em.trailing_zeros() as usize] = (*escapes.add(eidx)).saturating_add(ESCAPE_BASE);
                    em &= em - 1;
                }
            }
        }
        at.rank += count;
    }
}

/// 64 nibbles, a byte each. `odd` skips the first one.
#[inline]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi2,avx2,bmi1,bmi2,popcnt")]
fn nibbles64_avx512(bytes: &[u8; 64], odd: bool) -> core::arch::x86_64::__m512i {
    use core::arch::x86_64::*;
    let q = load512(bytes);
    let x = _mm512_shrdv_epi64(q, _mm512_alignr_epi64::<1>(q, q), _mm512_set1_epi64(if odd { 4 } else { 0 }));
    let w = _mm512_cvtepu8_epi16(_mm512_castsi512_si256(x));
    _mm512_and_si512(_mm512_or_si512(w, _mm512_slli_epi16::<4>(w)), _mm512_set1_epi16(0x0F0F))
}

/// See [`tf_decode_scalar`](super::tf_decode_scalar).
///
/// # Safety
/// The pointers of the run are what its fields say, and the CPU has the enabled features.
#[inline]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi2,avx2,bmi1,bmi2,popcnt")]
pub unsafe fn tf_decode_avx512(run: TfRun) {
    let TfRun { frequencies, ones, nibbles, escapes, position, count } = run;
    use core::arch::x86_64::*;
    // SAFETY: the caller passes a valid position, pads the streams and leaves room for whole blocks.
    unsafe {
        let at = &mut *position;
        let total = count as usize;
        let freqs = core::slice::from_raw_parts_mut(frequencies, total.next_multiple_of(64));
        let ones = core::slice::from_raw_parts(ones, (at.rank as usize + total).div_ceil(8) + super::tf::TF_PAD);
        let one = _mm512_set1_epi8(1);
        let two = _mm512_set1_epi8(2);
        let x17 = _mm512_set1_epi8(17);
        let (mut nb, mut e) = (at.nibble, at.escape);
        for (blk, out) in freqs.chunks_exact_mut(64).enumerate() {
            let i = (blk * 64) as u32;
            let rank = at.rank as usize + i as usize;
            let word = ones[rank / 8..].first_chunk::<9>().unwrap_or(&[0; 9]);
            let bits = _bzhi_u64(bits_of(word, rank % 8), (count - i).min(64));
            let mut v = one;
            if bits != 0 {
                v = _mm512_mask_expand_epi8(
                    one,
                    bits,
                    _mm512_add_epi8(nibbles64_avx512(&*nibbles.add(nb as usize / 2).cast(), nb % 2 != 0), two),
                );
                nb += _popcnt64(bits as i64) as u32;
                let em = _mm512_mask_cmpeq_epi8_mask(bits, v, x17);
                if em != 0 {
                    v = _mm512_mask_expand_epi8(
                        v,
                        em,
                        _mm512_adds_epu8(_mm512_loadu_si512(escapes.add(e as usize).cast()), x17),
                    );
                    e += _popcnt64(em as i64) as u32;
                }
            }
            _mm512_storeu_si512(out.as_mut_ptr().cast(), v);
        }
        at.rank += count;
        at.nibble = nb;
        at.escape = e;
    }
}
