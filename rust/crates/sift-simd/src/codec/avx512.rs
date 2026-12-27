//! x86_64 AVX-512 chunk-codec and columnar filter kernels.

use core::arch::x86_64::{
    __m512i, _mm512_add_epi64, _mm512_cmple_epu8_mask, _mm512_cmple_epu16_mask,
    _mm512_cmple_epu32_mask, _mm512_cmple_epu64_mask, _mm512_cvtepu8_epi64, _mm512_cvtepu16_epi64,
    _mm512_cvtepu32_epi64, _mm512_set1_epi8, _mm512_set1_epi16, _mm512_set1_epi32,
    _mm512_set1_epi64, _mm512_sub_epi8, _mm512_sub_epi16, _mm512_sub_epi32, _mm512_sub_epi64,
};

use super::{
    alp_f8_from_keys_scalar, for_i64_u8_scalar, for_i64_u16_scalar, for_i64_u32_scalar,
    for_i64_u64_scalar, range_u8_scalar, range_u16_scalar, range_u32_scalar, range_u64_scalar,
    zone_notnull_scalar, zone_range_scalar,
};
use crate::blocks::{lanes_word, map_chunks, word_blocks};
use crate::vec_x86::{load64, load128, load256, load512, store512, zip_word_blocks};

for_i64_kernel!(
    for_i64_u8_avx512,
    "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt",
    8,
    u8,
    _mm512_set1_epi64,
    _mm512_add_epi64,
    store512,
    |s| _mm512_cvtepu8_epi64(load64(s)),
    for_i64_u8_scalar
);

for_i64_kernel!(
    for_i64_u16_avx512,
    "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt",
    8,
    u16,
    _mm512_set1_epi64,
    _mm512_add_epi64,
    store512,
    |s| _mm512_cvtepu16_epi64(load128(s)),
    for_i64_u16_scalar
);

for_i64_kernel!(
    for_i64_u32_avx512,
    "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt",
    8,
    u32,
    _mm512_set1_epi64,
    _mm512_add_epi64,
    store512,
    |s| _mm512_cvtepu32_epi64(load256(s)),
    for_i64_u32_scalar
);

for_i64_kernel!(
    for_i64_u64_avx512,
    "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt",
    8,
    u64,
    _mm512_set1_epi64,
    _mm512_add_epi64,
    store512,
    load512,
    for_i64_u64_scalar
);

/// # Safety
/// Caller must ensure the required AVX-512, AVX2, BMI1, BMI2, and POPCNT features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub unsafe fn max32_avx512(a: &[u32]) -> u32 {
    use core::arch::x86_64::{_mm512_max_epu32, _mm512_reduce_max_epu32, _mm512_setzero_si512};
    let (blocks, rest) = a.as_chunks::<16>();
    let vmax = blocks.iter().fold(_mm512_setzero_si512(), |m, v| {
        _mm512_max_epu32(m, load512(v))
    });
    rest.iter()
        .fold(_mm512_reduce_max_epu32(vmax), |m, &x| m.max(x))
}

/// # Safety
/// Caller must ensure the required AVX-512, AVX2, BMI1, BMI2, and POPCNT features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub unsafe fn alp_f8_from_keys_avx512(a: &mut [i64]) {
    use core::arch::x86_64::{_mm512_srai_epi64, _mm512_srli_epi64, _mm512_xor_si512};
    let (blocks, rest) = a.as_chunks_mut::<8>();
    for block in blocks {
        let k = load512(block);
        let xor_mask = _mm512_srli_epi64::<1>(_mm512_srai_epi64::<63>(k));
        store512(block, _mm512_xor_si512(k, xor_mask));
    }
    alp_f8_from_keys_scalar(rest);
}

/// `_mm512_cmple_epu8_mask` over a whole 64-row word.
#[inline]
#[target_feature(enable = "avx512bw")]
fn le_u8(a: __m512i, b: __m512i) -> u64 {
    _mm512_cmple_epu8_mask(a, b)
}

macro_rules! range_avx512 {
    ($name:ident, $elem:ty, $signed:ty, $lanes:literal, $set1:ident, $sub:ident, $le:ident, $scalar:ident) => {
        /// # Safety
        /// The CPU must support the target features of this kernel.
        #[inline(never)]
        #[target_feature(
            enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt"
        )]
        pub unsafe fn $name(a: &[$elem], lo: $elem, span: $elem, bits: &mut [u64]) {
            let vlo = $set1(lo as $signed);
            let vspan = $set1(span as $signed);
            let lane = |x: &[$elem; $lanes]| u64::from($le($sub(load512(x), vlo), vspan));
            word_blocks(
                a,
                bits,
                |rows, slot| *slot = lanes_word(rows, lane),
                |a, bits| $scalar(a, lo, span, bits),
            );
        }
    };
}
range_avx512!(
    range_u8_avx512,
    u8,
    i8,
    64,
    _mm512_set1_epi8,
    _mm512_sub_epi8,
    le_u8,
    range_u8_scalar
);
range_avx512!(
    range_u16_avx512,
    u16,
    i16,
    32,
    _mm512_set1_epi16,
    _mm512_sub_epi16,
    _mm512_cmple_epu16_mask,
    range_u16_scalar
);
range_avx512!(
    range_u32_avx512,
    u32,
    i32,
    16,
    _mm512_set1_epi32,
    _mm512_sub_epi32,
    _mm512_cmple_epu32_mask,
    range_u32_scalar
);
range_avx512!(
    range_u64_avx512,
    u64,
    i64,
    8,
    _mm512_set1_epi64,
    _mm512_sub_epi64,
    _mm512_cmple_epu64_mask,
    range_u64_scalar
);

/// # Safety
/// Caller must ensure the required AVX-512, AVX2, BMI1, BMI2, and POPCNT features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub unsafe fn zone_range_avx512(mn: &[i64], mx: &[i64], lo: i64, hi: i64, keep: &mut [u64]) {
    use core::arch::x86_64::{_mm512_cmpge_epi64_mask, _mm512_cmple_epi64_mask, _mm512_set1_epi64};
    let vlo = _mm512_set1_epi64(lo);
    let vhi = _mm512_set1_epi64(hi);
    let inside = |mn: &[i64; 8], mx: &[i64; 8]| {
        u64::from(
            _mm512_cmpge_epi64_mask(load512(mx), vlo) & _mm512_cmple_epi64_mask(load512(mn), vhi),
        )
    };
    let tail = |mn: &[i64], mx: &[i64], keep: &mut [u64]| zone_range_scalar(mn, mx, lo, hi, keep);
    zip_word_blocks(mn, mx, keep, inside, |slot, ok| *slot = ok, tail);
}

/// # Safety
/// Caller must ensure the required AVX-512, AVX2, BMI1, BMI2, and POPCNT features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub unsafe fn zone_notnull_avx512(nnull: &[u32], nvals: &[u32], keep: &mut [u64]) {
    use core::arch::x86_64::_mm512_cmpneq_epu32_mask;
    let some =
        |n: &[u32; 16], v: &[u32; 16]| u64::from(_mm512_cmpneq_epu32_mask(load512(n), load512(v)));
    zip_word_blocks(
        nnull,
        nvals,
        keep,
        some,
        |slot, word| *slot &= word,
        zone_notnull_scalar,
    );
}
