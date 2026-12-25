//! x86_64 AVX2 range, LUT, and zone-map filter kernels.

use super::{
    lut_hit, lut_u32_scalar, range_u8_scalar, range_u16_scalar, range_u32_scalar, range_u64_scalar,
    zone_notnull_scalar, zone_range_scalar,
};
use crate::blocks::{lanes_word, word_blocks};
use crate::vec_x86::{load128, load256, movemask32, movemask64, zip_word_blocks};
use crate::words::pack_word;

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn range_u8_avx2(a: &[u8], lo: u8, span: u8, bits: &mut [u64]) {
    use core::arch::x86_64::{
        _mm256_cmpgt_epi8, _mm256_movemask_epi8, _mm256_set1_epi8, _mm256_sub_epi8,
    };
    let vlo = _mm256_set1_epi8(lo.wrapping_add(0x80) as i8);
    let vspan = _mm256_set1_epi8((span ^ 0x80) as i8);
    let lane = |x: &[u8; 32]| {
        u64::from(
            !(_mm256_movemask_epi8(_mm256_cmpgt_epi8(_mm256_sub_epi8(load256(x), vlo), vspan))
                as u32),
        )
    };
    word_blocks(
        a,
        bits,
        |rows, slot| *slot = lanes_word(rows, lane),
        |a, bits| range_u8_scalar(a, lo, span, bits),
    );
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn range_u16_avx2(a: &[u16], lo: u16, span: u16, bits: &mut [u64]) {
    use core::arch::x86_64::{
        _mm256_cmpgt_epi16, _mm256_movemask_epi8, _mm256_packs_epi16, _mm256_permute4x64_epi64,
        _mm256_set1_epi16, _mm256_sub_epi16,
    };
    let vlo = _mm256_set1_epi16(lo.wrapping_add(0x8000) as i16);
    let vspan = _mm256_set1_epi16((span ^ 0x8000) as i16);
    let lane = |x: &[u16; 32]| {
        let halves = x.as_chunks::<16>().0;
        let c0 = _mm256_cmpgt_epi16(_mm256_sub_epi16(load256(&halves[0]), vlo), vspan);
        let c1 = _mm256_cmpgt_epi16(_mm256_sub_epi16(load256(&halves[1]), vlo), vspan);
        let ordered = _mm256_permute4x64_epi64::<0xD8>(_mm256_packs_epi16(c0, c1));
        u64::from(!(_mm256_movemask_epi8(ordered) as u32))
    };
    word_blocks(
        a,
        bits,
        |rows, slot| *slot = lanes_word(rows, lane),
        |a, bits| range_u16_scalar(a, lo, span, bits),
    );
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn range_u32_avx2(a: &[u32], lo: u32, span: u32, bits: &mut [u64]) {
    use core::arch::x86_64::{
        _mm256_cmpgt_epi32, _mm256_movemask_epi8, _mm256_packs_epi16, _mm256_packs_epi32,
        _mm256_permutevar8x32_epi32, _mm256_set1_epi32, _mm256_setr_epi32, _mm256_sub_epi32,
    };
    let vlo = _mm256_set1_epi32(lo.wrapping_add(0x8000_0000) as i32);
    let vspan = _mm256_set1_epi32((span ^ 0x8000_0000) as i32);
    let perm = _mm256_setr_epi32(0, 4, 1, 5, 2, 6, 3, 7);
    let lane = |x: &[u32; 32]| {
        let q = x.as_chunks::<8>().0;
        let over = |v| _mm256_cmpgt_epi32(_mm256_sub_epi32(v, vlo), vspan);
        let [c0, c1, c2, c3] = [
            over(load256(&q[0])),
            over(load256(&q[1])),
            over(load256(&q[2])),
            over(load256(&q[3])),
        ];
        let b = _mm256_packs_epi16(_mm256_packs_epi32(c0, c1), _mm256_packs_epi32(c2, c3));
        u64::from(!(_mm256_movemask_epi8(_mm256_permutevar8x32_epi32(b, perm)) as u32))
    };
    word_blocks(
        a,
        bits,
        |rows, slot| *slot = lanes_word(rows, lane),
        |a, bits| range_u32_scalar(a, lo, span, bits),
    );
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn range_u64_avx2(a: &[u64], lo: u64, span: u64, bits: &mut [u64]) {
    use core::arch::x86_64::{_mm256_cmpgt_epi64, _mm256_set1_epi64x, _mm256_sub_epi64};
    let vlo = _mm256_set1_epi64x(lo.wrapping_add(1u64 << 63) as i64);
    let vspan = _mm256_set1_epi64x((span ^ (1u64 << 63)) as i64);
    let lane =
        |x: &[u64; 4]| movemask64(_mm256_cmpgt_epi64(_mm256_sub_epi64(load256(x), vlo), vspan));
    word_blocks(
        a,
        bits,
        |rows, slot| *slot = !lanes_word(rows, lane),
        |a, bits| range_u64_scalar(a, lo, span, bits),
    );
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn lut_u32_avx2(a: &[u32], lutbits: &[u64], bits: &mut [u64]) {
    use core::arch::x86_64::{
        _mm256_and_si256, _mm256_cmpeq_epi64, _mm256_cvtepu32_epi64, _mm256_i32gather_epi64,
        _mm256_set1_epi64x, _mm256_setzero_si256, _mm256_srlv_epi64,
    };
    let zero = _mm256_setzero_si256();
    let one = _mm256_set1_epi64x(1);
    let m63 = _mm256_set1_epi64x(63);
    let max_idx = (lutbits.len().saturating_mul(64)).min(i32::MAX as usize) as u32;
    let lane = |x: &[u32; 4]| {
        if x.iter().any(|&v| v >= max_idx) {
            return pack_word(x.iter().map(|&v| lut_hit(lutbits, v)));
        }
        let vidx = load128(&x.map(|v| (v >> 6) as i32));
        // SAFETY: every `v >> 6` of this group is below `lutbits.len()` and fits a non-negative `i32`.
        let words = unsafe { _mm256_i32gather_epi64::<8>(lutbits.as_ptr().cast::<i64>(), vidx) };
        let shift = _mm256_and_si256(_mm256_cvtepu32_epi64(load128(x)), m63);
        let bit = _mm256_and_si256(_mm256_srlv_epi64(words, shift), one);
        !movemask64(_mm256_cmpeq_epi64(bit, zero)) & 0xF
    };
    word_blocks(
        a,
        bits,
        |rows, slot| *slot = lanes_word(rows, lane),
        |a, bits| lut_u32_scalar(a, lutbits, bits),
    );
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn zone_range_avx2(mn: &[i64], mx: &[i64], lo: i64, hi: i64, keep: &mut [u64]) {
    use core::arch::x86_64::{_mm256_cmpgt_epi64, _mm256_or_si256, _mm256_set1_epi64x};
    let vlo = _mm256_set1_epi64x(lo);
    let vhi = _mm256_set1_epi64x(hi);
    let outside = |mn: &[i64; 4], mx: &[i64; 4]| {
        movemask64(_mm256_or_si256(
            _mm256_cmpgt_epi64(vlo, load256(mx)),
            _mm256_cmpgt_epi64(load256(mn), vhi),
        ))
    };
    let tail = |mn: &[i64], mx: &[i64], keep: &mut [u64]| zone_range_scalar(mn, mx, lo, hi, keep);
    zip_word_blocks(mn, mx, keep, outside, |slot, fail| *slot = !fail, tail);
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn zone_notnull_avx2(nnull: &[u32], nvals: &[u32], keep: &mut [u64]) {
    use core::arch::x86_64::_mm256_cmpeq_epi32;
    let all_null =
        |n: &[u32; 8], v: &[u32; 8]| movemask32(_mm256_cmpeq_epi32(load256(n), load256(v)));
    zip_word_blocks(
        nnull,
        nvals,
        keep,
        all_null,
        |slot, null| *slot &= !null,
        zone_notnull_scalar,
    );
}
