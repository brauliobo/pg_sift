//! Safe x86_64 vector loads, stores and mask helpers over fixed-size arrays, and the drivers only x86_64 kernels use.

use core::arch::x86_64::{
    __m128i, __m256, __m256d, __m256i, __m512, __m512d, __m512i, _mm_loadl_epi64, _mm_loadu_si128, _mm_storeu_si128,
    _mm256_and_si256, _mm256_blendv_pd, _mm256_castpd_si256, _mm256_castsi256_pd, _mm256_castsi256_ps,
    _mm256_cmpeq_epi32, _mm256_i32gather_epi64, _mm256_loadu_pd, _mm256_loadu_ps, _mm256_loadu_si256,
    _mm256_mask_i32gather_epi32, _mm256_min_epu32, _mm256_movemask_pd, _mm256_movemask_ps, _mm256_set1_epi32,
    _mm256_setzero_si256, _mm256_srli_epi32, _mm256_storeu_pd, _mm256_storeu_ps, _mm256_storeu_si256, _mm512_loadu_pd,
    _mm512_loadu_ps, _mm512_loadu_si512, _mm512_mask_compressstoreu_epi16, _mm512_mask_compressstoreu_epi32,
    _mm512_maskz_loadu_epi64, _mm512_maskz_loadu_pd, _mm512_storeu_pd, _mm512_storeu_ps, _mm512_storeu_si512,
};

/// Plain element types: no padding, and every bit pattern is a value.
pub(crate) trait Lane: Copy + Default {}

macro_rules! lanes {
    ($($t:ty),*) => { $(impl Lane for $t {})* };
}
lanes!(u8, i8, u16, i16, u32, i32, u64, i64, f32, f64, crate::bm25::Bmw128);

macro_rules! unaligned_io {
    ($feature:literal, $bytes:literal, $vec:ty, $load:ident = $loadu:ident, $store:ident = $storeu:ident) => {
        #[inline]
        #[target_feature(enable = $feature)]
        pub(crate) fn $load<T: Lane, const N: usize>(src: &[T; N]) -> $vec {
            const { assert!(size_of::<[T; N]>() == $bytes) };
            // SAFETY: `src` is exactly as wide as the vector and the load has no alignment requirement.
            unsafe { $loadu(src.as_ptr().cast()) }
        }

        #[inline]
        #[target_feature(enable = $feature)]
        pub(crate) fn $store<T: Lane, const N: usize>(dst: &mut [T; N], v: $vec) {
            const { assert!(size_of::<[T; N]>() == $bytes) };
            // SAFETY: `dst` is exactly as wide as the vector and the store has no alignment requirement.
            unsafe { $storeu(dst.as_mut_ptr().cast(), v) }
        }
    };
}
unaligned_io!("sse2", 16, __m128i, load128 = _mm_loadu_si128, store128 = _mm_storeu_si128);
unaligned_io!("avx", 32, __m256i, load256 = _mm256_loadu_si256, store256 = _mm256_storeu_si256);
unaligned_io!("avx", 32, __m256, load256f = _mm256_loadu_ps, store256f = _mm256_storeu_ps);
unaligned_io!("avx", 32, __m256d, load256d = _mm256_loadu_pd, store256d = _mm256_storeu_pd);
unaligned_io!("avx512f", 64, __m512i, load512 = _mm512_loadu_si512, store512 = _mm512_storeu_si512);
unaligned_io!("avx512f", 64, __m512, load512f = _mm512_loadu_ps, store512f = _mm512_storeu_ps);
unaligned_io!("avx512f", 64, __m512d, load512d = _mm512_loadu_pd, store512d = _mm512_storeu_pd);

macro_rules! compressstore512 {
    ($name:ident, $feature:literal, $elem:ty, $mask:ty, $inst:ident) => {
        #[inline]
        #[target_feature(enable = $feature)]
        pub(crate) fn $name(dst: &mut [$elem], mask: $mask, v: __m512i) {
            assert!(dst.len() >= mask.count_ones() as usize);
            // SAFETY: the assertion guarantees `dst` has room for every active lane of `mask`, and the store is unaligned.
            unsafe { $inst(dst.as_mut_ptr().cast(), mask, v) }
        }
    };
}
compressstore512!(compressstore512_u32, "avx512f", u32, u16, _mm512_mask_compressstoreu_epi32);
compressstore512!(compressstore512_u16, "avx512vbmi2", u16, u32, _mm512_mask_compressstoreu_epi16);

#[inline]
#[target_feature(enable = "avx512f")]
pub(crate) fn maskz_load512_i64(mask: u8, src: &[i64; 8]) -> __m512i {
    // SAFETY: `src` is 8 readable `i64`s and the masked load has no alignment requirement.
    unsafe { _mm512_maskz_loadu_epi64(mask, src.as_ptr()) }
}

#[inline]
#[target_feature(enable = "avx512f")]
pub(crate) fn maskz_load512_f64(mask: u8, src: &[f64; 8]) -> __m512d {
    // SAFETY: `src` is 8 readable `f64`s and the masked load has no alignment requirement.
    unsafe { _mm512_maskz_loadu_pd(mask, src.as_ptr()) }
}

/// Gathers four 64-bit lanes from `src` if every index is in bounds and fits a non-negative `i32`.
#[inline]
#[target_feature(enable = "avx2")]
pub(crate) fn gather64_4_checked<T: Lane>(src: &[T], idx: [u32; 4]) -> Option<__m256i> {
    const { assert!(size_of::<T>() == 8) };
    let lim = src.len().min(i32::MAX as usize);
    if idx.iter().any(|&i| (i as usize) >= lim) {
        return None;
    }
    // SAFETY: every index is `< src.len()` and non-negative as `i32`.
    Some(unsafe { _mm256_i32gather_epi64::<8>(src.as_ptr().cast(), load128(&idx)) })
}

/// Gathers eight 32-bit bitmap words from `bm` for lanes with `u <= lim32` (clamped to `bm`'s bit capacity),
/// returning `(in_range_mask, gathered_words)`.
#[inline]
#[target_feature(enable = "avx2")]
pub(crate) fn gather_bitmap32_avx2(bm: &[u64], u: __m256i, lim32: u32) -> (__m256i, __m256i) {
    let max_bit = (bm.len() as u64).saturating_mul(64);
    let zero = _mm256_setzero_si256();
    if max_bit == 0 {
        return (zero, zero);
    }
    let cap = lim32.min((max_bit - 1).min(u64::from(u32::MAX)) as u32);
    let vlim = _mm256_set1_epi32(cap as i32);
    let in_rng = _mm256_cmpeq_epi32(_mm256_min_epu32(u, vlim), u);
    let safe_u = _mm256_and_si256(u, in_rng);
    let widx = _mm256_srli_epi32::<5>(safe_u);
    // SAFETY: every active lane has `safe_u <= cap < bm.len() * 64`, so `widx = safe_u >> 5 < bm.len() * 2`
    // and `widx <= 0x07FF_FFFF <= i32::MAX`, in bounds of `bm` as `[u32]`.
    let words = unsafe { _mm256_mask_i32gather_epi32::<4>(zero, bm.as_ptr().cast(), widx, in_rng) };
    (in_rng, words)
}
/// Loads 8 bytes into the low half of a vector.
#[inline]
#[target_feature(enable = "sse2")]
pub(crate) fn load64<T: Lane, const N: usize>(src: &[T; N]) -> __m128i {
    const { assert!(size_of::<[T; N]>() == 8) };
    // SAFETY: `src` is 8 readable bytes, which is all `loadl_epi64` reads.
    unsafe { _mm_loadl_epi64(src.as_ptr().cast()) }
}

#[inline]
#[target_feature(enable = "avx")]
pub(crate) fn to_array256<T: Lane, const N: usize>(v: __m256i) -> [T; N] {
    let mut out = [T::default(); N];
    store256(&mut out, v);
    out
}

/// One bit per 32-bit lane: its sign.
#[inline]
#[target_feature(enable = "avx")]
pub(crate) fn movemask32(v: __m256i) -> u64 {
    _mm256_movemask_ps(_mm256_castsi256_ps(v)) as u64
}

/// One bit per 64-bit lane: its sign.
#[inline]
#[target_feature(enable = "avx")]
pub(crate) fn movemask64(v: __m256i) -> u64 {
    _mm256_movemask_pd(_mm256_castsi256_pd(v)) as u64
}

/// Takes the 64-bit lanes of `other` where the sign of `take` is set, else those of `base`.
#[inline]
#[target_feature(enable = "avx")]
pub(crate) fn select64(base: __m256i, other: __m256i, take: __m256i) -> __m256i {
    _mm256_castpd_si256(_mm256_blendv_pd(
        _mm256_castsi256_pd(base),
        _mm256_castsi256_pd(other),
        _mm256_castsi256_pd(take),
    ))
}

/// `word_blocks` over two columns of the same rows: joins the `L`-bit masks of each 64 rows and stores them with `put`.
#[inline(always)]
pub(crate) fn zip_word_blocks<T, const L: usize>(
    a: &[T],
    b: &[T],
    out: &mut [u64],
    mut mask: impl FnMut(&[T; L], &[T; L]) -> u64,
    mut put: impl FnMut(&mut u64, u64),
    tail: impl FnOnce(&[T], &[T], &mut [u64]),
) {
    let n = a.len().min(b.len());
    let words = n.div_ceil(64).min(out.len());
    let (a_groups, _) = a[..n].as_chunks::<64>();
    let (b_groups, _) = b[..n].as_chunks::<64>();
    let full = a_groups.len().min(words);
    for ((a, b), slot) in a_groups.iter().zip(b_groups).zip(&mut out[..full]) {
        let mut word = 0u64;
        for (k, (a, b)) in a.as_chunks::<L>().0.iter().zip(b.as_chunks::<L>().0).enumerate() {
            word |= mask(a, b) << (k * L);
        }
        put(slot, word);
    }
    if full < words {
        tail(&a[full * 64..n], &b[full * 64..n], &mut out[full..words]);
    }
}

#[inline(always)]
pub(crate) fn sum_chunks<T, const N: usize>(
    v: &[T],
    mut block: impl FnMut(&[T; N]) -> u32,
    tail: impl FnOnce(&[T]) -> u32,
) -> u32 {
    let (blocks, rest) = v.as_chunks::<N>();
    let mut sum = 0u32;
    for b in blocks {
        sum += block(b);
    }
    sum + tail(rest)
}
