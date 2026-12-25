//! x86_64 AVX2 and AVX-512 BM25 and LIKE kernels.

use core::arch::x86_64::{
    __m256i, _mm256_add_ps, _mm256_cvtepi32_ps, _mm256_cvtepu8_epi32, _mm256_cvtepu16_epi32,
    _mm256_div_ps, _mm256_mul_ps, _mm256_set1_ps, _mm512_add_ps, _mm512_cvtepi32_ps,
    _mm512_cvtepu8_epi32, _mm512_cvtepu16_epi32, _mm512_div_ps, _mm512_mul_ps, _mm512_set1_ps,
};

use super::{
    Bmw128, ascii_fold_lower_scalar, ascii_fold_upper_scalar, ascii_lower_byte,
    bm25_knorm_batch_scalar, bm25_score_batch_scalar, bmw128_ub_scalar, expand_dl_scalar,
    like_find_byte_scalar, like_match_prefix_scalar, sum_u8_scalar, tids_below_scalar,
    utf8_continuations,
};
use crate::blocks::{map_chunks, zip_chunks};
use crate::vec_x86::{
    load64, load128, load256, load256s, load512, load512s, store256, store256s, store512,
    store512s, sum_chunks, to_array256,
};

/// `0xFF` in the lanes of `v` holding one of the 26 letters from `first`.
#[inline]
#[target_feature(enable = "avx2")]
fn letters256(v: __m256i, first: u8) -> __m256i {
    use core::arch::x86_64::{_mm256_cmpgt_epi8, _mm256_set1_epi8, _mm256_sub_epi8};
    let from_min = _mm256_sub_epi8(v, _mm256_set1_epi8(first.wrapping_sub(128) as i8));
    _mm256_cmpgt_epi8(_mm256_set1_epi8((-128i8) + 26), from_min)
}

#[inline]
#[target_feature(enable = "avx2")]
fn lower256(v: __m256i) -> __m256i {
    use core::arch::x86_64::{_mm256_and_si256, _mm256_or_si256, _mm256_set1_epi8};
    _mm256_or_si256(
        v,
        _mm256_and_si256(letters256(v, b'A'), _mm256_set1_epi8(0x20)),
    )
}

/// The byte to search for and the bit to OR into each byte first, so that `fold_ascii` matches both cases.
#[inline(always)]
fn fold_needle(needle: u8, fold_ascii: bool) -> (u8, u8) {
    let target = if fold_ascii {
        ascii_lower_byte(needle)
    } else {
        needle
    };
    (
        target,
        if fold_ascii && target.is_ascii_lowercase() {
            0x20
        } else {
            0
        },
    )
}

/// The first position `hits` marks in the full `L`-byte blocks, else the one `tail` finds in the rest.
#[inline(always)]
fn find_in_blocks<const L: usize>(
    haystack: &[u8],
    mut hits: impl FnMut(&[u8; L]) -> u64,
    tail: impl FnOnce(&[u8]) -> Option<usize>,
) -> Option<usize> {
    let (blocks, rest) = haystack.as_chunks::<L>();
    for (k, block) in blocks.iter().enumerate() {
        let m = hits(block);
        if m != 0 {
            return Some(k * L + m.trailing_zeros() as usize);
        }
    }
    tail(rest).map(|off| blocks.len() * L + off)
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn ascii_fold_lower_avx2(src: &[u8], dst: &mut [u8]) -> bool {
    use core::arch::x86_64::{_mm256_movemask_epi8, _mm256_or_si256, _mm256_setzero_si256};
    let mut any_hi = _mm256_setzero_si256();
    let block = |s: &[u8; 32], d: &mut [u8; 32]| {
        let v = load256(s);
        any_hi = _mm256_or_si256(any_hi, v);
        store256(d, lower256(v));
    };
    let tail_hi = map_chunks(src, dst, block, ascii_fold_lower_scalar);
    (_mm256_movemask_epi8(any_hi) != 0) | tail_hi
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn ascii_fold_upper_avx2(src: &[u8], dst: &mut [u8]) {
    use core::arch::x86_64::{_mm256_and_si256, _mm256_andnot_si256, _mm256_set1_epi8};
    let bit20 = _mm256_set1_epi8(0x20);
    let block = |s: &[u8; 32], d: &mut [u8; 32]| {
        let v = load256(s);
        store256(
            d,
            _mm256_andnot_si256(_mm256_and_si256(letters256(v, b'a'), bit20), v),
        );
    };
    map_chunks(src, dst, block, ascii_fold_upper_scalar);
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn utf8_len_avx2(bytes: &[u8]) -> u32 {
    use core::arch::x86_64::{
        _mm_cmpgt_epi8, _mm_movemask_epi8, _mm_set1_epi8, _mm256_cmpgt_epi8, _mm256_movemask_epi8,
        _mm256_set1_epi8,
    };
    let bound = _mm256_set1_epi8(-0x40);
    let block = |v: &[u8; 32]| {
        (_mm256_movemask_epi8(_mm256_cmpgt_epi8(bound, load256(v))) as u32).count_ones()
    };
    let cont = sum_chunks(bytes, block, |rest| {
        let (half, rest) = rest.as_chunks::<16>();
        let half = half.first().map_or(0, |v| {
            (_mm_movemask_epi8(_mm_cmpgt_epi8(_mm_set1_epi8(-0x40), load128(v))) as u32)
                .count_ones()
        });
        half + utf8_continuations(rest)
    });
    (bytes.len() as u32) - cont
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn sum_u8_avx2(p: &[u8]) -> u32 {
    use core::arch::x86_64::{
        _mm_add_epi64, _mm_cvtsi128_si64, _mm_sad_epu8, _mm_setzero_si128, _mm_srli_si128,
        _mm256_add_epi64, _mm256_castsi256_si128, _mm256_extracti128_si256, _mm256_sad_epu8,
        _mm256_setzero_si256,
    };
    let (blocks, rest) = p.as_chunks::<32>();
    let zero = _mm256_setzero_si256();
    let mut acc = zero;
    for v in blocks {
        acc = _mm256_add_epi64(acc, _mm256_sad_epu8(load256(v), zero));
    }
    let mut s = _mm_add_epi64(
        _mm256_castsi256_si128(acc),
        _mm256_extracti128_si256::<1>(acc),
    );
    let (half, rest) = rest.as_chunks::<16>();
    for v in half {
        s = _mm_add_epi64(s, _mm_sad_epu8(load128(v), _mm_setzero_si128()));
    }
    let sum = (_mm_cvtsi128_si64(s) as u64)
        .wrapping_add(_mm_cvtsi128_si64(_mm_srli_si128::<8>(s)) as u64) as u32;
    sum.wrapping_add(sum_u8_scalar(rest))
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn expand_dl_avx2(dst: &mut [u16], src: &[u8], n: usize, bits: u8) {
    use core::arch::x86_64::{
        __m128i, __m256i, _mm_and_si128, _mm_loadl_epi64, _mm_loadu_si128, _mm_set1_epi8,
        _mm_srli_epi16, _mm_unpackhi_epi8, _mm_unpacklo_epi8, _mm256_cvtepu8_epi16,
        _mm256_storeu_si256,
    };
    let n = n.min(dst.len());
    let mut i = 0usize;
    if bits == 8 {
        while i + 32 <= n {
            // SAFETY: `i + 32 <= n` guarantees 32 bytes in `src` and 32 `u16`s in `dst`.
            unsafe {
                _mm256_storeu_si256(
                    dst.as_mut_ptr().add(i).cast::<__m256i>(),
                    _mm256_cvtepu8_epi16(_mm_loadu_si128(src.as_ptr().add(i).cast::<__m128i>())),
                );
                _mm256_storeu_si256(
                    dst.as_mut_ptr().add(i + 16).cast::<__m256i>(),
                    _mm256_cvtepu8_epi16(_mm_loadu_si128(
                        src.as_ptr().add(i + 16).cast::<__m128i>(),
                    )),
                );
            }
            i += 32;
        }
        if i + 16 <= n {
            // SAFETY: `i + 16 <= n`.
            unsafe {
                _mm256_storeu_si256(
                    dst.as_mut_ptr().add(i).cast::<__m256i>(),
                    _mm256_cvtepu8_epi16(_mm_loadu_si128(src.as_ptr().add(i).cast::<__m128i>())),
                );
            }
            i += 16;
        }
    } else {
        let nib = _mm_set1_epi8(15);
        while i + 32 <= n {
            // SAFETY: `i + 32 <= n` guarantees 16 bytes in `src[i/2..]` and 32 `u16`s in `dst[i..]`.
            unsafe {
                let b = _mm_loadu_si128(src.as_ptr().add(i >> 1).cast::<__m128i>());
                let lo = _mm_and_si128(b, nib);
                let hi = _mm_and_si128(_mm_srli_epi16::<4>(b), nib);
                _mm256_storeu_si256(
                    dst.as_mut_ptr().add(i).cast::<__m256i>(),
                    _mm256_cvtepu8_epi16(_mm_unpacklo_epi8(lo, hi)),
                );
                _mm256_storeu_si256(
                    dst.as_mut_ptr().add(i + 16).cast::<__m256i>(),
                    _mm256_cvtepu8_epi16(_mm_unpackhi_epi8(lo, hi)),
                );
            }
            i += 32;
        }
        if i + 16 <= n {
            // SAFETY: `i + 16 <= n` guarantees 8 bytes in `src[i/2..]` and 16 `u16`s in `dst[i..]`.
            unsafe {
                let b = _mm_loadl_epi64(src.as_ptr().add(i >> 1).cast::<__m128i>());
                let p = _mm_unpacklo_epi8(
                    _mm_and_si128(b, nib),
                    _mm_and_si128(_mm_srli_epi16::<4>(b), nib),
                );
                _mm256_storeu_si256(
                    dst.as_mut_ptr().add(i).cast::<__m256i>(),
                    _mm256_cvtepu8_epi16(p),
                );
            }
            i += 16;
        }
    }
    expand_dl_scalar(
        &mut dst[i..n],
        &src[if bits == 8 { i } else { i >> 1 }..],
        n - i,
        bits,
    );
}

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

/// `knorm[i] = c0 + c1 * dl[i]` and `scores[i] += w * tf[i] / (tf[i] + knorm[i])` over `$lanes` rows at a time.
macro_rules! bm25_batch_kernels {
    ($knorm_name:ident, $score_name:ident, $features:literal, $lanes:literal, $set1:ident, $add:ident, $mul:ident,
     $div:ident, $load:ident, $store:ident, $widen_dl:expr, $widen_tf:expr) => {
        /// # Safety
        /// The CPU must support the target features of this kernel.
        #[inline(never)]
        #[target_feature(enable = $features)]
        pub unsafe fn $knorm_name(knorm: &mut [f32], dl: &[u16], c0: f32, c1: f32) {
            let (vc0, vc1) = ($set1(c0), $set1(c1));
            let block = |dl: &[u16; $lanes], knorm: &mut [f32; $lanes]| {
                $store(knorm, $add(vc0, $mul(vc1, $widen_dl(dl))));
            };
            map_chunks(dl, knorm, block, |dl, knorm| {
                bm25_knorm_batch_scalar(knorm, dl, c0, c1)
            });
        }

        /// # Safety
        /// The CPU must support the target features of this kernel.
        #[inline(never)]
        #[target_feature(enable = $features)]
        pub unsafe fn $score_name(scores: &mut [f32], tf: &[u8], knorm: &[f32], w: f32) {
            let vw = $set1(w);
            let block = |scores: &mut [f32; $lanes], tf: &[u8; $lanes], knorm: &[f32; $lanes]| {
                let t = $widen_tf(tf);
                let x = $div(t, $add(t, $load(knorm)));
                $store(scores, $add($load(scores), $mul(vw, x)));
            };
            zip_chunks(scores, tf, knorm, block, |scores, tf, knorm| {
                bm25_score_batch_scalar(scores, tf, knorm, w)
            });
        }
    };
}
bm25_batch_kernels!(
    bm25_knorm_batch_avx2,
    bm25_score_batch_avx2,
    "avx2,bmi1,bmi2,popcnt",
    8,
    _mm256_set1_ps,
    _mm256_add_ps,
    _mm256_mul_ps,
    _mm256_div_ps,
    load256s,
    store256s,
    |dl| _mm256_cvtepi32_ps(_mm256_cvtepu16_epi32(load128(dl))),
    |tf| _mm256_cvtepi32_ps(_mm256_cvtepu8_epi32(load64(tf)))
);
bm25_batch_kernels!(
    bm25_knorm_batch_avx512,
    bm25_score_batch_avx512,
    "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt",
    16,
    _mm512_set1_ps,
    _mm512_add_ps,
    _mm512_mul_ps,
    _mm512_div_ps,
    load512s,
    store512s,
    |dl| _mm512_cvtepi32_ps(_mm512_cvtepu16_epi32(load256(dl))),
    |tf| _mm512_cvtepi32_ps(_mm512_cvtepu8_epi32(load128(tf)))
);

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn like_find_byte_avx2(haystack: &[u8], needle: u8, fold_ascii: bool) -> Option<usize> {
    use core::arch::x86_64::{
        _mm256_cmpeq_epi8, _mm256_movemask_epi8, _mm256_or_si256, _mm256_set1_epi8,
    };
    let (target, fold_or) = fold_needle(needle, fold_ascii);
    let vt = _mm256_set1_epi8(target as i8);
    let vor = _mm256_set1_epi8(fold_or as i8);
    let hits = |b: &[u8; 32]| {
        u64::from(
            _mm256_movemask_epi8(_mm256_cmpeq_epi8(_mm256_or_si256(load256(b), vor), vt)) as u32,
        )
    };
    find_in_blocks(haystack, hits, |rest| {
        like_find_byte_scalar(rest, needle, fold_ascii)
    })
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn like_match_prefix_avx2(haystack: &[u8], prefix: &[u8], fold_ascii: bool) -> bool {
    use core::arch::x86_64::{_mm256_cmpeq_epi8, _mm256_movemask_epi8};
    if haystack.len() < prefix.len() {
        return false;
    }
    let (a, a_rest) = haystack[..prefix.len()].as_chunks::<32>();
    let (b, b_rest) = prefix.as_chunks::<32>();
    let equal =
        |a: __m256i, b: __m256i| _mm256_movemask_epi8(_mm256_cmpeq_epi8(a, b)) as u32 == u32::MAX;
    if fold_ascii {
        for (a, b) in a.iter().zip(b) {
            if !equal(lower256(load256(a)), lower256(load256(b))) {
                return false;
            }
        }
        like_match_prefix_scalar(a_rest, b_rest, true)
    } else {
        for (a, b) in a.iter().zip(b) {
            if !equal(load256(a), load256(b)) {
                return false;
            }
        }
        a_rest == b_rest
    }
}

/// # Safety
/// Caller must ensure the required AVX-512, AVX2, BMI1, BMI2, and POPCNT features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub unsafe fn ascii_fold_lower_avx512(src: &[u8], dst: &mut [u8]) -> bool {
    use core::arch::x86_64::{
        _mm512_cmpge_epu8_mask, _mm512_cmple_epu8_mask, _mm512_mask_add_epi8, _mm512_movepi8_mask,
        _mm512_or_si512, _mm512_set1_epi8, _mm512_setzero_si512,
    };
    let va = _mm512_set1_epi8(b'A' as i8);
    let vz = _mm512_set1_epi8(b'Z' as i8);
    let bit20 = _mm512_set1_epi8(0x20);
    let mut any_hi = _mm512_setzero_si512();
    let block = |s: &[u8; 64], d: &mut [u8; 64]| {
        let v = load512(s);
        let is_up = _mm512_cmpge_epu8_mask(v, va) & _mm512_cmple_epu8_mask(v, vz);
        any_hi = _mm512_or_si512(any_hi, v);
        store512(d, _mm512_mask_add_epi8(v, is_up, v, bit20));
    };
    let tail_hi = map_chunks(src, dst, block, ascii_fold_lower_scalar);
    (_mm512_movepi8_mask(any_hi) != 0) | tail_hi
}

/// # Safety
/// Caller must ensure the required AVX-512, AVX2, BMI1, BMI2, and POPCNT features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub unsafe fn ascii_fold_upper_avx512(src: &[u8], dst: &mut [u8]) {
    use core::arch::x86_64::{
        _mm512_cmpge_epu8_mask, _mm512_cmple_epu8_mask, _mm512_mask_sub_epi8, _mm512_set1_epi8,
    };
    let va = _mm512_set1_epi8(b'a' as i8);
    let vz = _mm512_set1_epi8(b'z' as i8);
    let bit20 = _mm512_set1_epi8(0x20);
    let block = |s: &[u8; 64], d: &mut [u8; 64]| {
        let v = load512(s);
        let is_lo = _mm512_cmpge_epu8_mask(v, va) & _mm512_cmple_epu8_mask(v, vz);
        store512(d, _mm512_mask_sub_epi8(v, is_lo, v, bit20));
    };
    map_chunks(src, dst, block, ascii_fold_upper_scalar);
}

/// # Safety
/// Caller must ensure the required AVX-512, AVX2, BMI1, BMI2, and POPCNT features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub unsafe fn utf8_len_avx512(bytes: &[u8]) -> u32 {
    use core::arch::x86_64::{_mm512_cmpgt_epi8_mask, _mm512_set1_epi8};
    let bound = _mm512_set1_epi8(-0x40);
    let block = |v: &[u8; 64]| _mm512_cmpgt_epi8_mask(bound, load512(v)).count_ones();
    (bytes.len() as u32) - sum_chunks(bytes, block, utf8_continuations)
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

/// # Safety
/// Caller must ensure the required AVX-512, AVX2, BMI1, BMI2, and POPCNT features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub unsafe fn like_find_byte_avx512(
    haystack: &[u8],
    needle: u8,
    fold_ascii: bool,
) -> Option<usize> {
    use core::arch::x86_64::{_mm512_cmpeq_epi8_mask, _mm512_or_si512, _mm512_set1_epi8};
    let (target, fold_or) = fold_needle(needle, fold_ascii);
    let vt = _mm512_set1_epi8(target as i8);
    let vor = _mm512_set1_epi8(fold_or as i8);
    let hits = |b: &[u8; 64]| _mm512_cmpeq_epi8_mask(_mm512_or_si512(load512(b), vor), vt);
    find_in_blocks(haystack, hits, |rest| {
        like_find_byte_scalar(rest, needle, fold_ascii)
    })
}
