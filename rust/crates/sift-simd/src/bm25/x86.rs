//! x86_64 AVX2 and AVX-512 BM25 kernels.

use super::{Bmw128, bmw128_ub_scalar, tids_below_scalar};
use crate::vec_x86::{load256, load512, sum_chunks, to_array256};

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn bmw128_ub_avx2(arr: &[Bmw128], k1_1mb: f32, k1_b_inv: f32, w_scale: f32) -> f32 {
    use core::arch::x86_64::{
        __m256i, _CMP_GT_OQ, _mm_cvtss_f32, _mm_max_ps, _mm_max_ss, _mm_movehl_ps, _mm_shuffle_ps,
        _mm256_add_ps, _mm256_and_si256, _mm256_blendv_ps, _mm256_castps256_ps128, _mm256_cmp_ps,
        _mm256_cvtepi32_ps, _mm256_div_ps, _mm256_extractf128_ps, _mm256_loadu_si256,
        _mm256_max_ps, _mm256_mul_ps, _mm256_set1_epi32, _mm256_set1_ps, _mm256_setzero_ps,
        _mm256_srli_epi32,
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
    let m4 = _mm_max_ps(
        _mm256_castps256_ps128(vbest),
        _mm256_extractf128_ps::<1>(vbest),
    );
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
pub unsafe fn tids_below_avx2(tids: &[u64], lim: u64) -> u32 {
    use core::arch::x86_64::{
        _mm256_cmpgt_epi64, _mm256_set1_epi64x, _mm256_setzero_si256, _mm256_sub_epi64,
        _mm256_xor_si256,
    };
    let (blocks, rest) = tids.as_chunks::<4>();
    let bias = _mm256_set1_epi64x(i64::MIN);
    let vlim = _mm256_xor_si256(_mm256_set1_epi64x(lim as i64), bias);
    let mut acc = _mm256_setzero_si256();
    for v in blocks {
        acc = _mm256_sub_epi64(
            acc,
            _mm256_cmpgt_epi64(vlim, _mm256_xor_si256(load256(v), bias)),
        );
    }
    let c = to_array256::<u64, 4>(acc)
        .into_iter()
        .fold(0u64, u64::wrapping_add) as u32;
    c + tids_below_scalar(rest, lim)
}

/// # Safety
/// Caller must ensure the required AVX-512, AVX2, BMI1, BMI2, and POPCNT features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub unsafe fn tids_below_avx512(tids: &[u64], lim: u64) -> u32 {
    use core::arch::x86_64::{_mm512_cmplt_epu64_mask, _mm512_set1_epi64};
    let vlim = _mm512_set1_epi64(lim as i64);
    let block = |v: &[u64; 8]| _mm512_cmplt_epu64_mask(load512(v), vlim).count_ones();
    sum_chunks(tids, block, |rest| tids_below_scalar(rest, lim))
}
