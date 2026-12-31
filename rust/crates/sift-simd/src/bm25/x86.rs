//! x86_64 AVX2 and AVX-512 BM25 kernels.

use super::tf::{ESCAPE_BASE, EXPAND, TfRun, bits_of};
use super::{Bmw128, bmw128_ub_scalar, tids_below_scalar};
use crate::vec_x86::{load64, load256, load512, sum_chunks, to_array256};

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn bmw128_ub_avx2(arr: &[Bmw128], k1_1mb: f32, k1_b_inv: f32, w_scale: f32) -> f32 {
    use core::arch::x86_64::{
        __m256i, _CMP_GT_OQ, _mm_cvtss_f32, _mm_max_ps, _mm_max_ss, _mm_movehl_ps, _mm_shuffle_ps, _mm256_add_ps,
        _mm256_and_si256, _mm256_blendv_ps, _mm256_castps256_ps128, _mm256_cmp_ps, _mm256_cvtepi32_ps, _mm256_div_ps,
        _mm256_extractf128_ps, _mm256_loadu_si256, _mm256_max_ps, _mm256_mul_ps, _mm256_set1_epi32, _mm256_set1_ps,
        _mm256_setzero_ps, _mm256_srli_epi32,
    };
    let n = arr.len();
    let vff = _mm256_set1_epi32(0xFF);
    let vk1_1mb = _mm256_set1_ps(k1_1mb);
    let vk1_b_inv = _mm256_set1_ps(k1_b_inv);
    let vw = _mm256_set1_ps(w_scale);
    let vzero = _mm256_setzero_ps();
    let mut vbest = vzero;
    let mut i = 0usize;

    while i + 8 <= n {
        // SAFETY: `Bmw128` is `#[repr(C)]` 4 bytes; `i + 8 <= n` guarantees 32 bytes readable.
        let raw = unsafe { _mm256_loadu_si256(arr.as_ptr().add(i).cast::<__m256i>()) };
        let tf = _mm256_cvtepi32_ps(_mm256_and_si256(raw, vff));
        let dl = _mm256_cvtepi32_ps(_mm256_srli_epi32::<16>(raw));
        let denom = _mm256_add_ps(_mm256_add_ps(tf, vk1_1mb), _mm256_mul_ps(vk1_b_inv, dl));
        let s = _mm256_blendv_ps(
            vw,
            _mm256_div_ps(_mm256_mul_ps(vw, tf), denom),
            _mm256_cmp_ps::<_CMP_GT_OQ>(denom, vzero),
        );
        vbest = _mm256_max_ps(s, vbest);
        i += 8;
    }
    let m4 = _mm_max_ps(_mm256_castps256_ps128(vbest), _mm256_extractf128_ps::<1>(vbest));
    let m2 = _mm_max_ps(m4, _mm_movehl_ps(m4, m4));
    let mut best = _mm_cvtss_f32(_mm_max_ss(m2, _mm_shuffle_ps::<1>(m2, m2)));
    let tail = bmw128_ub_scalar(&arr[i..], k1_1mb, k1_b_inv, w_scale);
    if tail > best {
        best = tail;
    }
    best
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
        let one = _mm_set1_epi8(1);
        let x17 = _mm_set1_epi8(17);
        let mut nibs = [0u8; 64 + 16];
        for i in (0..count).step_by(64) {
            let rank = at.rank as usize + i as usize;
            let bits = _bzhi_u64(bits_of(&*ones.add(rank / 8).cast(), rank % 8), (count - i).min(64));
            if bits == 0 {
                let v1 = _mm256_set1_epi8(1);
                _mm256_storeu_si256(frequencies.add(i as usize).cast(), v1);
                _mm256_storeu_si256(frequencies.add(i as usize + 32).cast(), v1);
                continue;
            }
            let [low, high] = nibbles64_avx2(&*nibbles.add(at.nibble as usize / 2).cast(), at.nibble % 2 != 0);
            _mm256_storeu_si256(nibs.as_mut_ptr().cast(), low);
            _mm256_storeu_si256(nibs.as_mut_ptr().add(32).cast(), high);
            at.nibble += _popcnt64(bits as i64) as u32;
            let mut k = 0usize;
            for j in (0..64).step_by(8) {
                let b = ((bits >> j) & 0xFF) as u32;
                let v = _mm_max_epu8(
                    _mm_shuffle_epi8(_mm_loadu_si128(nibs.as_ptr().add(k).cast()), load64(&EXPAND[b as usize])),
                    one,
                );
                _mm_storel_epi64(frequencies.add(i as usize + j).cast(), v);
                k += b.count_ones() as usize;
                let mut em = (_mm_movemask_epi8(_mm_cmpeq_epi8(v, x17)) as u32) & b;
                while em != 0 {
                    let eidx = at.escape as usize;
                    at.escape += 1;
                    *frequencies.add(i as usize + j + em.trailing_zeros() as usize) =
                        (*escapes.add(eidx)).saturating_add(ESCAPE_BASE);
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
        let one = _mm512_set1_epi8(1);
        let two = _mm512_set1_epi8(2);
        let x17 = _mm512_set1_epi8(17);
        let (mut nb, mut e) = (at.nibble, at.escape);
        for i in (0..count).step_by(64) {
            let rank = at.rank as usize + i as usize;
            let bits = _bzhi_u64(bits_of(&*ones.add(rank / 8).cast(), rank % 8), (count - i).min(64));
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
            _mm512_storeu_si512(frequencies.add(i as usize).cast(), v);
        }
        at.rank += count;
        at.nibble = nb;
        at.escape = e;
    }
}
