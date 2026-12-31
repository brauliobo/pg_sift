//! x86_64 AVX2 and AVX-512 bitset kernels.

use core::arch::x86_64::{
    _mm256_and_si256, _mm256_andnot_si256, _mm256_or_si256, _mm512_and_si512, _mm512_andnot_si512, _mm512_or_si512,
};

use super::{
    bits_and_assign_scalar, bits_and_scalar, bits_andnot_assign_scalar, bits_andnot_scalar, bits_count_bytes_scalar,
    bits_from_slice, bits_or_assign_scalar, bits_or_scalar, bytes_to_bits_by, count_nonzero_u8_scalar, flags_by,
    masked_words, push_bits, select_bits, tail_mask,
};
use crate::blocks::{map_chunks, zip_chunks};
use crate::vec_x86::{
    Lane, compressstore512_u16, compressstore512_u32, load64, load256, load512, store128, store256, store512,
    sum_chunks,
};

/// The AVX-512 form of `select_bits`: each `lanes`-bit part of a word is compressed into `out` while its positions fit,
/// else appended one by one.
#[inline(always)]
fn compress_bits<T>(
    words: impl Iterator<Item = u64>,
    out: &mut [T],
    lanes: u32,
    pos: impl Fn(usize, u32) -> T,
    mut compress: impl FnMut(&mut [T], usize, u32, u64),
) -> usize {
    let mut n = 0usize;
    for (w, word) in words.enumerate() {
        if word == 0 {
            continue;
        }
        for q in 0..64 / lanes {
            let base = q * lanes;
            let part = (word >> base) & (u64::MAX >> (64 - lanes));
            if part == 0 {
                continue;
            }
            if let Some(slots) = out[n..].get_mut(..part.count_ones() as usize) {
                compress(slots, w, base, part);
                n += slots.len();
            } else {
                push_bits(out, &mut n, part, |bit| pos(w, base + bit));
            }
        }
    }
    n
}

bit_op_kernels! {
    "avx2,bmi1,bmi2,popcnt", 4, load256, store256;
    bits_and_avx2, bits_and_assign_avx2, _mm256_and_si256, bits_and_scalar, bits_and_assign_scalar;
    bits_or_avx2, bits_or_assign_avx2, _mm256_or_si256, bits_or_scalar, bits_or_assign_scalar;
    bits_andnot_avx2, bits_andnot_assign_avx2, |a, b| _mm256_andnot_si256(b, a),
        bits_andnot_scalar, bits_andnot_assign_scalar;
}
bit_op_kernels! {
    "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt", 8, load512, store512;
    bits_and_avx512, bits_and_assign_avx512, _mm512_and_si512, bits_and_scalar, bits_and_assign_scalar;
    bits_or_avx512, bits_or_assign_avx512, _mm512_or_si512, bits_or_scalar, bits_or_assign_scalar;
    bits_andnot_avx512, bits_andnot_assign_avx512, |a, b| _mm512_andnot_si512(b, a),
        bits_andnot_scalar, bits_andnot_assign_scalar;
}

#[inline]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
fn popcount_blocks_avx2<T: Lane, const N: usize>(blocks: &[[T; N]]) -> u64 {
    use core::arch::x86_64::{
        _mm256_add_epi8, _mm256_add_epi64, _mm256_and_si256, _mm256_extract_epi64, _mm256_sad_epu8, _mm256_set1_epi8,
        _mm256_setr_epi8, _mm256_setzero_si256, _mm256_shuffle_epi8, _mm256_srli_epi16,
    };
    let lut = _mm256_setr_epi8(
        0, 1, 1, 2, 1, 2, 2, 3, 1, 2, 2, 3, 2, 3, 3, 4, 0, 1, 1, 2, 1, 2, 2, 3, 1, 2, 2, 3, 2, 3, 3, 4,
    );
    let low = _mm256_set1_epi8(0x0F);
    let zero = _mm256_setzero_si256();
    let mut acc = zero;
    for v in blocks {
        let v = load256(v);
        let c = _mm256_add_epi8(
            _mm256_shuffle_epi8(lut, _mm256_and_si256(v, low)),
            _mm256_shuffle_epi8(lut, _mm256_and_si256(_mm256_srli_epi16(v, 4), low)),
        );
        acc = _mm256_add_epi64(acc, _mm256_sad_epu8(c, zero));
    }
    (_mm256_extract_epi64::<0>(acc) as u64)
        .wrapping_add(_mm256_extract_epi64::<1>(acc) as u64)
        .wrapping_add(_mm256_extract_epi64::<2>(acc) as u64)
        .wrapping_add(_mm256_extract_epi64::<3>(acc) as u64)
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn bits_count_avx2(words: &[u64]) -> u64 {
    let mut total = 0u64;
    let rest = if words.len() >= 8 {
        let (blocks, rest) = words.as_chunks::<4>();
        total = popcount_blocks_avx2(blocks);
        rest
    } else {
        words
    };
    for &w in rest {
        total += u64::from(w.count_ones());
    }
    total
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn bits_count_bytes_avx2(bytes: &[u8]) -> u64 {
    if bytes.len() < 64 {
        return bits_count_bytes_scalar(bytes);
    }
    let (blocks, rest) = bytes.as_chunks::<32>();
    popcount_blocks_avx2(blocks) + bits_count_bytes_scalar(rest)
}

/// # Safety
/// Caller must ensure the required AVX-512, AVX2, BMI1, BMI2, and POPCNT features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt")]
pub fn bits_count_avx512(words: &[u64]) -> u64 {
    use core::arch::x86_64::{_mm512_add_epi64, _mm512_popcnt_epi64, _mm512_reduce_add_epi64, _mm512_setzero_si512};
    let (blocks, rest) = words.as_chunks::<8>();
    let mut acc = _mm512_setzero_si512();
    for v in blocks {
        acc = _mm512_add_epi64(acc, _mm512_popcnt_epi64(load512(v)));
    }
    let tail: u64 = rest.iter().map(|w| u64::from(w.count_ones())).sum();
    _mm512_reduce_add_epi64(acc) as u64 + tail
}

/// # Safety
/// Caller must ensure the required AVX-512, AVX2, BMI1, BMI2, and POPCNT features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt")]
pub fn bits_count_bytes_avx512(bytes: &[u8]) -> u64 {
    use core::arch::x86_64::{_mm512_add_epi64, _mm512_popcnt_epi64, _mm512_reduce_add_epi64, _mm512_setzero_si512};
    let (blocks, rest) = bytes.as_chunks::<64>();
    let mut acc = _mm512_setzero_si512();
    for v in blocks {
        acc = _mm512_add_epi64(acc, _mm512_popcnt_epi64(load512(v)));
    }
    _mm512_reduce_add_epi64(acc) as u64 + bits_count_bytes_scalar(rest)
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn bits_and_count_avx2(a: &[u64], b: &[u64]) -> u64 {
    a.iter().zip(b).map(|(a, b)| u64::from((a & b).count_ones())).sum()
}

/// # Safety
/// Caller must ensure the required AVX-512, AVX2, BMI1, BMI2, and POPCNT features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt")]
pub fn bits_and_count_avx512(a: &[u64], b: &[u64]) -> u64 {
    use core::arch::x86_64::{_mm512_add_epi64, _mm512_popcnt_epi64, _mm512_reduce_add_epi64, _mm512_setzero_si512};
    let n = a.len().min(b.len());
    let ((a, a_rest), (b, b_rest)) = (a[..n].as_chunks::<8>(), b[..n].as_chunks::<8>());
    let mut acc = _mm512_setzero_si512();
    for (a, b) in a.iter().zip(b) {
        acc = _mm512_add_epi64(acc, _mm512_popcnt_epi64(_mm512_and_si512(load512(a), load512(b))));
    }
    let tail: u64 = a_rest.iter().zip(b_rest).map(|(a, b)| u64::from((a & b).count_ones())).sum();
    _mm512_reduce_add_epi64(acc) as u64 + tail
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn bits_to_idx_avx2(bits: &[u64], base: u32, out: &mut [u32]) -> usize {
    use core::arch::x86_64::{_mm256_add_epi32, _mm256_cvtepu8_epi32, _mm256_set1_epi32};
    select_bits(
        bits.iter().copied(),
        out,
        4,
        |w| base.wrapping_add((w as u32).wrapping_mul(64)),
        |first, bit| first.wrapping_add(bit),
        |slots, first, from, row| {
            let from = _mm256_set1_epi32(first.wrapping_add(from) as i32);
            store256(slots, _mm256_add_epi32(_mm256_cvtepu8_epi32(load64(row)), from));
        },
    )
}

/// # Safety
/// Caller must ensure the required AVX-512, AVX2, BMI1, BMI2, and POPCNT features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub fn bits_to_idx_avx512(bits: &[u64], base: u32, out: &mut [u32]) -> usize {
    use core::arch::x86_64::{_mm512_add_epi32, _mm512_set1_epi32, _mm512_setr_epi32};
    let iota = _mm512_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15);
    let wbase = |w: usize| base.wrapping_add((w as u32).wrapping_mul(64));
    compress_bits(
        bits.iter().copied(),
        out,
        16,
        |w, bit| wbase(w).wrapping_add(bit),
        |slots, w, from, part| {
            let vals = _mm512_add_epi32(iota, _mm512_set1_epi32(wbase(w).wrapping_add(from) as i32));
            compressstore512_u32(slots, part as u16, vals);
        },
    )
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn bits_to_flags_avx2(bits: &[u64], n: usize, flags: &mut [u8]) {
    use core::arch::x86_64::{
        _mm256_cmpeq_epi8, _mm256_set1_epi8, _mm256_set1_epi32, _mm256_setr_epi8, _mm256_shuffle_epi8,
    };
    let shuf = _mm256_setr_epi8(
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 3, 3, 3, 3, 3, 3, 3, 3,
    );
    let bit_mask = _mm256_setr_epi8(
        1, 2, 4, 8, 16, 32, 64, -128, 1, 2, 4, 8, 16, 32, 64, -128, 1, 2, 4, 8, 16, 32, 64, -128, 1, 2, 4, 8, 16, 32,
        64, -128,
    );
    let ones = _mm256_set1_epi8(1);
    flags_by(bits, n, flags, |word, out: &mut [u8; 32]| {
        let bcast = _mm256_shuffle_epi8(_mm256_set1_epi32(word as i32), shuf);
        let eq = _mm256_cmpeq_epi8(_mm256_and_si256(bcast, bit_mask), bit_mask);
        store256(out, _mm256_and_si256(eq, ones));
    });
}

/// # Safety
/// Caller must ensure the required AVX-512, AVX2, BMI1, BMI2, and POPCNT features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub fn bits_to_flags_avx512(bits: &[u64], n: usize, flags: &mut [u8]) {
    use core::arch::x86_64::_mm512_maskz_set1_epi8;
    flags_by(bits, n, flags, |word, out: &mut [u8; 64]| store512(out, _mm512_maskz_set1_epi8(word, 1)));
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn bytes_to_bits_avx2(flags: &[u8], invert: bool, out: &mut [u8]) {
    use core::arch::x86_64::{_mm256_cmpeq_epi8, _mm256_movemask_epi8, _mm256_setzero_si256};
    let zero = _mm256_setzero_si256();
    bytes_to_bits_by(flags, invert, out, |f: &[u8; 32]| {
        let zeros = _mm256_movemask_epi8(_mm256_cmpeq_epi8(load256(f), zero)) as u32;
        (if invert { zeros } else { !zeros }).to_le_bytes()
    });
}

/// # Safety
/// Caller must ensure the required AVX-512, AVX2, BMI1, BMI2, and POPCNT features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub fn bytes_to_bits_avx512(flags: &[u8], invert: bool, out: &mut [u8]) {
    use core::arch::x86_64::{_mm512_cmpeq_epi8_mask, _mm512_cmpneq_epi8_mask, _mm512_setzero_si512};
    let zero = _mm512_setzero_si512();
    bytes_to_bits_by(flags, invert, out, |f: &[u8; 64]| {
        let v = load512(f);
        let m = if invert { _mm512_cmpeq_epi8_mask(v, zero) } else { _mm512_cmpneq_epi8_mask(v, zero) };
        m.to_le_bytes()
    });
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn count_nonzero_u8_avx2(a: &[u8]) -> u32 {
    use core::arch::x86_64::{_mm256_cmpeq_epi8, _mm256_movemask_epi8, _mm256_setzero_si256};
    let zero = _mm256_setzero_si256();
    let block = |v: &[u8; 32]| (!(_mm256_movemask_epi8(_mm256_cmpeq_epi8(load256(v), zero)) as u32)).count_ones();
    sum_chunks(a, block, count_nonzero_u8_scalar)
}

/// # Safety
/// Caller must ensure the required AVX-512, AVX2, BMI1, BMI2, and POPCNT features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub fn count_nonzero_u8_avx512(a: &[u8]) -> u32 {
    use core::arch::x86_64::{_mm512_cmpneq_epi8_mask, _mm512_setzero_si512};
    let zero = _mm512_setzero_si512();
    sum_chunks(a, |v: &[u8; 64]| _mm512_cmpneq_epi8_mask(load512(v), zero).count_ones(), count_nonzero_u8_scalar)
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn mask_to_sel16_avx2(sel: &mut [u16], mask: &[u64], n: u16) -> u16 {
    use core::arch::x86_64::{_mm_add_epi16, _mm_cvtepu8_epi16, _mm_set1_epi16};
    select_bits(
        masked_words(mask, usize::from(n)),
        sel,
        4,
        |w| (w * 64) as u16,
        |first, bit| first + bit as u16,
        |slots, first, from, row| {
            let from = _mm_set1_epi16(first.wrapping_add(from as u16) as i16);
            store128(slots, _mm_add_epi16(_mm_cvtepu8_epi16(load64(row)), from));
        },
    ) as u16
}

/// # Safety
/// Caller must ensure the required AVX-512, AVX2, BMI1, BMI2, and POPCNT features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi2,avx2,bmi1,bmi2,popcnt")]
pub fn mask_to_sel16_avx512(sel: &mut [u16], mask: &[u64], n: u16) -> u16 {
    use core::arch::x86_64::{_mm512_add_epi16, _mm512_set1_epi16};
    const IOTA: [i16; 32] = [
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29,
        30, 31,
    ];
    let iota = load512(&IOTA);
    let wbase = |w: usize| (w * 64) as u16;
    compress_bits(
        masked_words(mask, usize::from(n)),
        sel,
        32,
        |w, bit| wbase(w) + bit as u16,
        |slots, w, from, part| {
            let vals = _mm512_add_epi16(iota, _mm512_set1_epi16(wbase(w).wrapping_add(from as u16) as i16));
            compressstore512_u16(slots, part as u32, vals);
        },
    ) as u16
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn bitscatter_valid_avx2(row_bits: &mut [u64], dense_bits: &[u64], valid_bits: &[u64], nrows: u32) {
    use core::arch::x86_64::_pdep_u64;
    let nwords = (nrows as usize).div_ceil(64).min(row_bits.len()).min(valid_bits.len());
    let last = tail_mask(nrows as usize);
    let mut k = 0u32;

    for w in 0..nwords {
        let v = valid_bits[w] & if w + 1 == nwords { last } else { u64::MAX };
        if v == 0 {
            row_bits[w] = 0;
        } else {
            row_bits[w] = _pdep_u64(bits_from_slice(dense_bits, k), v);
            k = k.wrapping_add(v.count_ones());
        }
    }
}
