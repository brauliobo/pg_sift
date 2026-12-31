//! x86_64 SSE4.2, AVX2, and AVX-512 aggregation kernels.

use core::arch::x86_64::{
    __m256d, __m256i, __m512d, _mm256_cmp_pd, _mm256_cmpeq_epi32, _mm256_cmpeq_epi64, _mm256_cmpgt_epi32,
    _mm256_cmpgt_epi64, _mm256_movemask_pd, _mm256_set1_epi32, _mm256_set1_epi64x, _mm256_set1_pd, _mm512_cmp_pd_mask,
    _mm512_cmpeq_epi32_mask, _mm512_cmpeq_epi64_mask, _mm512_cmpge_epi32_mask, _mm512_cmpge_epi64_mask,
    _mm512_cmpgt_epi32_mask, _mm512_cmpgt_epi64_mask, _mm512_cmple_epi32_mask, _mm512_cmple_epi64_mask,
    _mm512_cmplt_epi32_mask, _mm512_cmplt_epi64_mask, _mm512_cmpneq_epi32_mask, _mm512_cmpneq_epi64_mask,
    _mm512_set1_epi32, _mm512_set1_epi64, _mm512_set1_pd,
};

use super::{
    CmpOp, F8_NAN_BITS, ak_f8_key, any_row_selected, cmp_f64_scalar, cmp_i32_scalar, cmp_i64_scalar, cmp_sel,
    crc32c_hw, f8_extrema_resolve, f64_tail_sum, hash_lanes, ht_next_occupied_scalar, in_set_i64_scalar, selected,
    tail_lt8,
};
use crate::blocks::{lanes_word, word_blocks};
use crate::vec_x86::{
    load128, load256, load256d, load512, load512d, maskz_load512_f64, maskz_load512_i64, movemask32, movemask64,
    select64, store256, store256d, store512, store512d, to_array256,
};

#[inline]
#[target_feature(enable = "sse4.2")]
fn crc32c_tail_lt8(crc: u32, s: &[u8]) -> u32 {
    use core::arch::x86_64::{_mm_crc32_u8, _mm_crc32_u16, _mm_crc32_u32};
    tail_lt8(crc, s, |c, w| _mm_crc32_u32(c, w), |c, w| _mm_crc32_u16(c, w), |c, b| _mm_crc32_u8(c, b))
}

/// # Safety
/// Caller must ensure SSE4.2 is supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "sse4.2")]
fn crc32c_update_sse42_long(crc: u32, data: &[u8]) -> u32 {
    use core::arch::x86_64::{_mm_crc32_u8, _mm_crc32_u16, _mm_crc32_u32, _mm_crc32_u64};
    crc32c_hw(
        crc,
        data,
        u64::from,
        |c| c as u32,
        |c, w| _mm_crc32_u64(c, w),
        |c, w| _mm_crc32_u32(c, w),
        |c, w| _mm_crc32_u16(c, w),
        |c, b| _mm_crc32_u8(c, b),
    )
}

/// # Safety
/// Caller must ensure SSE4.2 is supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "sse4.2")]
pub fn crc32c_update_sse42(crc: u32, data: &[u8]) -> u32 {
    use core::arch::x86_64::_mm_crc32_u64;
    if data.len() >= 24 {
        return crc32c_update_sse42_long(crc, data);
    }
    let Some((w0, r0)) = data.split_first_chunk::<8>() else {
        return crc32c_tail_lt8(crc, data);
    };
    let c = _mm_crc32_u64(u64::from(crc), u64::from_le_bytes(*w0));
    let Some((w1, r1)) = r0.split_first_chunk::<8>() else {
        return crc32c_tail_lt8(c as u32, r0);
    };
    let c = _mm_crc32_u64(c, u64::from_le_bytes(*w1));
    crc32c_tail_lt8(c as u32, r1)
}

#[inline(always)]
fn read_tail_lt8(s: &[u8]) -> u64 {
    tail_lt8(
        (0u64, 0u32),
        s,
        |(_, _), w| (u64::from(w), 32),
        |(v, s), w| (v | (u64::from(w) << s), s + 16),
        |(v, s), b| (v | (u64::from(b) << s), s),
    )
    .0
}

/// 3-lane CRC32C hash core using inline SSE4.2 `_mm_crc32_u64` instructions.
///
/// # Safety
/// Caller must ensure SSE4.2 is supported on the current CPU.
#[inline]
#[target_feature(enable = "sse4.2")]
pub fn agg_hash_core_sse42(w0: u64, mut rem: &[u8], total: u32) -> u64 {
    use core::arch::x86_64::_mm_crc32_u64;
    let mut c0 = _mm_crc32_u64(0x9E37_79B9, w0);
    let mut c1 = 0x85EB_CA6Bu64;
    let mut c2 = 0xC2B2_AE35u64;
    while let Some((t, rest)) = rem.split_first_chunk::<24>() {
        let (q, _) = t.as_chunks::<8>();
        c1 = _mm_crc32_u64(c1, u64::from_le_bytes(q[0]));
        c2 = _mm_crc32_u64(c2, u64::from_le_bytes(q[1]));
        c0 = _mm_crc32_u64(c0, u64::from_le_bytes(q[2]));
        rem = rest;
    }
    if let Some((a, rest)) = rem.split_first_chunk::<8>() {
        c1 = _mm_crc32_u64(c1, u64::from_le_bytes(*a));
        rem = rest;
        if let Some((b, rest)) = rem.split_first_chunk::<8>() {
            c2 = _mm_crc32_u64(c2, u64::from_le_bytes(*b));
            if !rest.is_empty() {
                c0 = _mm_crc32_u64(c0, read_tail_lt8(rest));
            }
        } else if !rem.is_empty() {
            c2 = _mm_crc32_u64(c2, read_tail_lt8(rem));
        }
    } else if !rem.is_empty() {
        c1 = _mm_crc32_u64(c1, read_tail_lt8(rem));
    }
    super::hash1(((c1 << 32) | u64::from(c0 as u32)) ^ c2.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ u64::from(total))
}

/// Batched 3-lane CRC32C wide-key hashing using inline SSE4.2 `_mm_crc32_u64` instructions.
///
/// # Safety
/// Caller must ensure SSE4.2 is supported on the current CPU.
#[inline(always)]
fn hash_lanes_finish(c0: u64, c1: u64, c2_mix: u64, total: u64) -> u64 {
    super::hash1(((c1 << 32) | u64::from(c0 as u32)) ^ c2_mix ^ total)
}

#[inline(never)]
#[target_feature(enable = "sse4.2")]
pub fn wide_batch_hash_sse42(buf: &[u8], off: &[u32], len: &[u32], nulls: &[u64], hash: &mut [u64]) {
    use core::arch::x86_64::_mm_crc32_u64;
    const HASH_S0: u64 = 0x9E37_79B9;
    const HASH_S1: u64 = 0x85EB_CA6B;
    const HASH_S2: u64 = 0xC2B2_AE35;
    const FIB64: u64 = 0x9E37_79B9_7F4A_7C15;
    const S2_MIX: u64 = HASH_S2.wrapping_mul(FIB64);
    let n = off.len().min(len.len()).min(nulls.len()).min(hash.len());
    let (off, len, nulls, hash) = (&off[..n], &len[..n], &nulls[..n], &mut hash[..n]);
    for k in 0..n {
        let (start, total) = (off[k] as usize, len[k]);
        let Some(s) = buf.get(start..start + total as usize) else {
            continue;
        };
        let (q, rem) = s.as_chunks::<8>();
        let h = match (q, rem) {
            ([w0], []) => hash_lanes_finish(_mm_crc32_u64(HASH_S0, u64::from_le_bytes(*w0)), HASH_S1, S2_MIX, 8),
            ([w0, w1], []) => hash_lanes_finish(
                _mm_crc32_u64(HASH_S0, u64::from_le_bytes(*w0)),
                _mm_crc32_u64(HASH_S1, u64::from_le_bytes(*w1)),
                S2_MIX,
                16,
            ),
            ([w0, w1, w2], []) => hash_lanes_finish(
                _mm_crc32_u64(HASH_S0, u64::from_le_bytes(*w0)),
                _mm_crc32_u64(HASH_S1, u64::from_le_bytes(*w1)),
                _mm_crc32_u64(HASH_S2, u64::from_le_bytes(*w2)).wrapping_mul(FIB64),
                24,
            ),
            ([w0, w1, w2, w3], []) => hash_lanes_finish(
                _mm_crc32_u64(_mm_crc32_u64(HASH_S0, u64::from_le_bytes(*w0)), u64::from_le_bytes(*w3)),
                _mm_crc32_u64(HASH_S1, u64::from_le_bytes(*w1)),
                _mm_crc32_u64(HASH_S2, u64::from_le_bytes(*w2)).wrapping_mul(FIB64),
                32,
            ),
            ([], tail) => {
                hash_lanes_finish(_mm_crc32_u64(HASH_S0, read_tail_lt8(tail)), HASH_S1, S2_MIX, u64::from(total))
            }
            _ => s
                .split_first_chunk::<8>()
                .map_or(0, |(w0, rest)| agg_hash_core_sse42(u64::from_le_bytes(*w0), rest, total)),
        };
        hash[k] = super::hash1(h ^ nulls[k]);
    }
}

/// The `lt` and `eq` words of 64 rows compared `L` at a time.
#[inline(always)]
fn lt_eq_words<T, const L: usize>(rows: &[T; 64], mut lane: impl FnMut(&[T; L]) -> (u64, u64)) -> (u64, u64) {
    let (mut lt, mut eq) = (0u64, 0u64);
    for (k, lanes) in rows.as_chunks::<L>().0.iter().enumerate() {
        let (l, e) = lane(lanes);
        lt |= l << (k * L);
        eq |= e << (k * L);
    }
    (lt, eq)
}

macro_rules! cmp_avx2 {
    ($name:ident, $elem:ty, $lanes:literal, $full:literal, $set1:ident, $eq:ident, $gt:ident, $bits:ident,
     $scalar:ident) => {
        /// # Safety
        /// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
        #[inline(never)]
        #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
        pub fn $name(dst: &mut [u64], v: &[$elem], op: CmpOp, c: $elem) {
            let vc = $set1(c);
            let lane = |x: &[$elem; $lanes]| {
                let vx = load256(x);
                cmp_sel(op, $bits($gt(vc, vx)), $bits($eq(vx, vc)), $full)
            };
            word_blocks(v, dst, |rows, slot| *slot = lanes_word(rows, lane), |v, dst| $scalar(dst, v, op, c));
        }
    };
}
cmp_avx2!(
    cmp_i32_avx2,
    i32,
    8,
    0xFF,
    _mm256_set1_epi32,
    _mm256_cmpeq_epi32,
    _mm256_cmpgt_epi32,
    movemask32,
    cmp_i32_scalar
);

macro_rules! cmp_avx512 {
    ($name:ident, $elem:ty, $lanes:literal, $set1:ident, $eq:ident, $ne:ident, $lt:ident, $le:ident, $gt:ident,
     $ge:ident, $scalar:ident) => {
        /// # Safety
        /// The CPU must support the target features of this kernel.
        #[inline(never)]
        #[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
        pub fn $name(dst: &mut [u64], v: &[$elem], op: CmpOp, c: $elem) {
            let vc = $set1(c);
            let lane = |x: &[$elem; $lanes]| {
                let vx = load512(x);
                u64::from(match op {
                    CmpOp::Eq => $eq(vx, vc),
                    CmpOp::Ne => $ne(vx, vc),
                    CmpOp::Lt => $lt(vx, vc),
                    CmpOp::Le => $le(vx, vc),
                    CmpOp::Gt => $gt(vx, vc),
                    CmpOp::Ge => $ge(vx, vc),
                })
            };
            word_blocks(v, dst, |rows, slot| *slot = lanes_word(rows, lane), |v, dst| $scalar(dst, v, op, c));
        }
    };
}
cmp_avx512!(
    cmp_i32_avx512,
    i32,
    16,
    _mm512_set1_epi32,
    _mm512_cmpeq_epi32_mask,
    _mm512_cmpneq_epi32_mask,
    _mm512_cmplt_epi32_mask,
    _mm512_cmple_epi32_mask,
    _mm512_cmpgt_epi32_mask,
    _mm512_cmpge_epi32_mask,
    cmp_i32_scalar
);

cmp_avx2!(
    cmp_i64_avx2,
    i64,
    4,
    0xF,
    _mm256_set1_epi64x,
    _mm256_cmpeq_epi64,
    _mm256_cmpgt_epi64,
    movemask64,
    cmp_i64_scalar
);

cmp_avx512!(
    cmp_i64_avx512,
    i64,
    8,
    _mm512_set1_epi64,
    _mm512_cmpeq_epi64_mask,
    _mm512_cmpneq_epi64_mask,
    _mm512_cmplt_epi64_mask,
    _mm512_cmple_epi64_mask,
    _mm512_cmpgt_epi64_mask,
    _mm512_cmpge_epi64_mask,
    cmp_i64_scalar
);

/// `(lt, eq)` of one lane group in PostgreSQL order: against a NaN constant the NaN rows are equal and the rest less.
#[inline(always)]
fn f8_lt_eq(
    c_nan: bool,
    full: u64,
    unordered: impl FnOnce() -> u64,
    ordered: impl FnOnce() -> (u64, u64),
) -> (u64, u64) {
    if c_nan {
        let eq = unordered();
        (!eq & full, eq)
    } else {
        ordered()
    }
}

macro_rules! cmp_f64 {
    ($name:ident, $features:literal, $lanes:literal, $full:literal, $set1:ident, $load:ident, $cmp:ident) => {
        /// # Safety
        /// The CPU must support the target features of this kernel.
        #[inline(never)]
        #[target_feature(enable = $features)]
        pub fn $name(dst: &mut [u64], v: &[f64], op: CmpOp, c: f64) {
            use core::arch::x86_64::{_CMP_EQ_OQ, _CMP_LT_OQ, _CMP_UNORD_Q};
            let vc = $set1(c);
            let c_nan = c.is_nan();
            let lane = |x: &[f64; $lanes]| {
                let vx = $load(x);
                let ordered = || ($cmp::<_CMP_LT_OQ>(vx, vc), $cmp::<_CMP_EQ_OQ>(vx, vc));
                f8_lt_eq(c_nan, $full, || $cmp::<_CMP_UNORD_Q>(vx, vx), ordered)
            };
            let block = |rows: &[f64; 64], slot: &mut u64| {
                let (lt, eq) = lt_eq_words(rows, lane);
                *slot = cmp_sel(op, lt, eq, u64::MAX);
            };
            word_blocks(v, dst, block, |v, dst| cmp_f64_scalar(dst, v, op, c));
        }
    };
}

#[inline]
#[target_feature(enable = "avx")]
fn cmp_pd256<const PRED: i32>(a: __m256d, b: __m256d) -> u64 {
    _mm256_movemask_pd(_mm256_cmp_pd::<PRED>(a, b)) as u64
}

#[inline]
#[target_feature(enable = "avx512f")]
fn cmp_pd512<const PRED: i32>(a: __m512d, b: __m512d) -> u64 {
    u64::from(_mm512_cmp_pd_mask::<PRED>(a, b))
}

cmp_f64!(cmp_f64_avx2, "avx2,bmi1,bmi2,popcnt", 4, 0xF, _mm256_set1_pd, load256d, cmp_pd256);
cmp_f64!(
    cmp_f64_avx512,
    "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt",
    8,
    0xFF,
    _mm512_set1_pd,
    load512d,
    cmp_pd512
);

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn in_set_i64_avx2(out: &mut [u64], v: &[i64], set: &[i64]) {
    use core::arch::x86_64::{_mm256_cmpeq_epi64, _mm256_or_si256, _mm256_set1_epi64x, _mm256_setzero_si256};
    if set.is_empty() {
        return in_set_i64_scalar(out, v, set);
    }
    let lane = |x: &[i64; 4]| {
        let vx = load256(x);
        let mut hit = _mm256_setzero_si256();
        for &s in set {
            hit = _mm256_or_si256(hit, _mm256_cmpeq_epi64(vx, _mm256_set1_epi64x(s)));
        }
        movemask64(hit)
    };
    word_blocks(v, out, |rows, slot| *slot = lanes_word(rows, lane), |v, out| in_set_i64_scalar(out, v, set));
}

/// # Safety
/// Caller must ensure the required AVX-512, AVX2, BMI1, BMI2, and POPCNT features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub fn in_set_i64_avx512(out: &mut [u64], v: &[i64], set: &[i64]) {
    use core::arch::x86_64::{_mm512_cmpeq_epi64_mask, _mm512_set1_epi64};
    if set.is_empty() {
        return in_set_i64_scalar(out, v, set);
    }
    let lane = |x: &[i64; 8]| {
        let vx = load512(x);
        u64::from(set.iter().fold(0u8, |m, &s| m | _mm512_cmpeq_epi64_mask(vx, _mm512_set1_epi64(s))))
    };
    word_blocks(v, out, |rows, slot| *slot = lanes_word(rows, lane), |v, out| in_set_i64_scalar(out, v, set));
}

#[inline]
#[target_feature(enable = "avx2")]
fn lanes64_mask4_avx2(m4: u32) -> __m256i {
    use core::arch::x86_64::{_mm256_and_si256, _mm256_cmpeq_epi64, _mm256_set1_epi64x, _mm256_setr_epi64x};
    let bits = _mm256_setr_epi64x(1, 2, 4, 8);
    _mm256_cmpeq_epi64(_mm256_and_si256(_mm256_set1_epi64x(i64::from(m4)), bits), bits)
}

/// The `lanes` mask bits of the rows from `i`.
#[inline(always)]
fn mask_bits(mask: &[u64], i: usize, lanes: u32) -> u64 {
    (mask[i >> 6] >> (i & 63)) & ((1u64 << lanes) - 1)
}

/// Exact `i64` sum: `run` returns the sums of the low halves, high halves and sign bits of up to 65536 rows from
/// the given row, few enough for the 64-bit lanes not to overflow.
#[inline(always)]
fn sum_i64_limbs<const L: usize>(
    v: &[i64],
    mask: Option<&[u64]>,
    mut run: impl FnMut(usize, &[[i64; L]]) -> [u128; 3],
) -> i128 {
    let (blocks, rest) = v.as_chunks::<L>();
    let mut total = 0u128;
    for (c, chunk) in blocks.chunks(65536 / L).enumerate() {
        let [lo, hi, neg] = run(c * 65536, chunk);
        total = total.wrapping_add(lo).wrapping_add(hi << 32).wrapping_sub(neg << 64);
    }
    for x in selected(rest, mask, v.len() - rest.len()) {
        total = total.wrapping_add(i128::from(x) as u128);
    }
    total as i128
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn sum_i64_avx2(v: &[i64], mask: Option<&[u64]>) -> i128 {
    use core::arch::x86_64::{
        _mm256_add_epi64, _mm256_and_si256, _mm256_set1_epi64x, _mm256_setzero_si256, _mm256_srli_epi64,
    };
    let lo32 = _mm256_set1_epi64x(0xFFFF_FFFF);
    sum_i64_limbs(v, mask, |from, chunk: &[[i64; 4]]| {
        let [mut lo, mut hi, mut neg] = [_mm256_setzero_si256(); 3];
        for (k, lanes) in chunk.iter().enumerate() {
            let mut x = load256(lanes);
            if let Some(m) = mask {
                x = _mm256_and_si256(x, lanes64_mask4_avx2(mask_bits(m, from + k * 4, 4) as u32));
            }
            lo = _mm256_add_epi64(lo, _mm256_and_si256(x, lo32));
            hi = _mm256_add_epi64(hi, _mm256_srli_epi64::<32>(x));
            neg = _mm256_add_epi64(neg, _mm256_srli_epi64::<63>(x));
        }
        [lo, hi, neg].map(|acc| to_array256::<u64, 4>(acc).iter().map(|&x| u128::from(x)).sum())
    })
}

/// # Safety
/// Caller must ensure the required AVX-512, AVX2, BMI1, BMI2, and POPCNT features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub fn sum_i64_avx512(v: &[i64], mask: Option<&[u64]>) -> i128 {
    use core::arch::x86_64::{
        _mm512_add_epi64, _mm512_and_si512, _mm512_reduce_add_epi64, _mm512_set1_epi64, _mm512_setzero_si512,
        _mm512_srli_epi64,
    };
    let lo32 = _mm512_set1_epi64(0xFFFF_FFFF);
    sum_i64_limbs(v, mask, |from, chunk: &[[i64; 8]]| {
        let [mut lo, mut hi, mut neg] = [_mm512_setzero_si512(); 3];
        for (k, lanes) in chunk.iter().enumerate() {
            let x = match mask {
                None => load512(lanes),
                Some(m) => maskz_load512_i64(mask_bits(m, from + k * 8, 8) as u8, lanes),
            };
            lo = _mm512_add_epi64(lo, _mm512_and_si512(x, lo32));
            hi = _mm512_add_epi64(hi, _mm512_srli_epi64::<32>(x));
            neg = _mm512_add_epi64(neg, _mm512_srli_epi64::<63>(x));
        }
        [lo, hi, neg].map(|acc| u128::from(_mm512_reduce_add_epi64(acc) as u64))
    })
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn sum_f64_avx2(v: &[f64], mask: Option<&[u64]>, init: f64) -> f64 {
    use core::arch::x86_64::{_mm256_add_pd, _mm256_and_pd, _mm256_castsi256_pd, _mm256_setzero_pd};
    let (blocks, rest) = v.as_chunks::<8>();
    let [mut acc0, mut acc1] = [_mm256_setzero_pd(); 2];
    for (k, block) in blocks.iter().enumerate() {
        let (halves, _) = block.as_chunks::<4>();
        let (mut x0, mut x1) = (load256d(&halves[0]), load256d(&halves[1]));
        if let Some(m) = mask {
            let m8 = mask_bits(m, k * 8, 8) as u32;
            x0 = _mm256_and_pd(x0, _mm256_castsi256_pd(lanes64_mask4_avx2(m8 & 0xF)));
            x1 = _mm256_and_pd(x1, _mm256_castsi256_pd(lanes64_mask4_avx2(m8 >> 4)));
        }
        acc0 = _mm256_add_pd(acc0, x0);
        acc1 = _mm256_add_pd(acc1, x1);
    }
    let mut a = [0.0f64; 8];
    let (halves, _) = a.as_chunks_mut::<4>();
    store256d(&mut halves[0], acc0);
    store256d(&mut halves[1], acc1);
    f64_tail_sum(a, rest, mask, v.len() - rest.len(), init)
}

/// # Safety
/// Caller must ensure the required AVX-512, AVX2, BMI1, BMI2, and POPCNT features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub fn sum_f64_avx512(v: &[f64], mask: Option<&[u64]>, init: f64) -> f64 {
    use core::arch::x86_64::{_mm512_add_pd, _mm512_setzero_pd};
    let (blocks, rest) = v.as_chunks::<8>();
    let mut acc = _mm512_setzero_pd();
    for (k, block) in blocks.iter().enumerate() {
        let x = match mask {
            None => load512d(block),
            Some(m) => maskz_load512_f64(mask_bits(m, k * 8, 8) as u8, block),
        };
        acc = _mm512_add_pd(acc, x);
    }
    let mut a = [0.0f64; 8];
    store512d(&mut a, acc);
    f64_tail_sum(a, rest, mask, v.len() - rest.len(), init)
}

/// Minimum and maximum of the keys of the selected rows; `lanes` computes `key` of 4 rows.
#[inline]
#[target_feature(enable = "avx2")]
fn minmax_keys_avx2<T: Copy>(
    v: &[T],
    mask: Option<&[u64]>,
    lanes: impl Fn(&[T; 4]) -> __m256i,
    key: impl Fn(T) -> i64,
) -> (i64, i64) {
    use core::arch::x86_64::{_mm256_and_si256, _mm256_cmpgt_epi64, _mm256_set1_epi64x};
    let (blocks, rest) = v.as_chunks::<4>();
    let mut vlo = _mm256_set1_epi64x(i64::MAX);
    let mut vhi = _mm256_set1_epi64x(i64::MIN);
    for (k, block) in blocks.iter().enumerate() {
        let x = lanes(block);
        let mut lt = _mm256_cmpgt_epi64(vlo, x);
        let mut gt = _mm256_cmpgt_epi64(x, vhi);
        if let Some(m) = mask {
            let lm = lanes64_mask4_avx2(mask_bits(m, k * 4, 4) as u32);
            lt = _mm256_and_si256(lt, lm);
            gt = _mm256_and_si256(gt, lm);
        }
        vlo = select64(vlo, x, lt);
        vhi = select64(vhi, x, gt);
    }
    let lo = to_array256::<i64, 4>(vlo).into_iter().fold(i64::MAX, i64::min);
    let hi = to_array256::<i64, 4>(vhi).into_iter().fold(i64::MIN, i64::max);
    selected(rest, mask, v.len() - rest.len()).map(key).fold((lo, hi), |(lo, hi), k| (lo.min(k), hi.max(k)))
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn minmax_i64_avx2(v: &[i64], mask: Option<&[u64]>) -> Option<(i64, i64)> {
    any_row_selected(mask, v.len()).then(|| minmax_keys_avx2(v, mask, |x| load256(x), |x| x))
}

/// # Safety
/// Caller must ensure the required AVX-512, AVX2, BMI1, BMI2, and POPCNT features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub fn minmax_i64_avx512(v: &[i64], mask: Option<&[u64]>) -> Option<(i64, i64)> {
    use core::arch::x86_64::{
        _mm512_mask_max_epi64, _mm512_mask_min_epi64, _mm512_max_epi64, _mm512_min_epi64, _mm512_reduce_max_epi64,
        _mm512_reduce_min_epi64, _mm512_set1_epi64,
    };
    if !any_row_selected(mask, v.len()) {
        return None;
    }
    let (blocks, rest) = v.as_chunks::<8>();
    let mut vlo = _mm512_set1_epi64(i64::MAX);
    let mut vhi = _mm512_set1_epi64(i64::MIN);
    for (k, block) in blocks.iter().enumerate() {
        let x = load512(block);
        match mask {
            None => {
                vlo = _mm512_min_epi64(vlo, x);
                vhi = _mm512_max_epi64(vhi, x);
            }
            Some(m) => {
                let m8 = mask_bits(m, k * 8, 8) as u8;
                vlo = _mm512_mask_min_epi64(vlo, m8, vlo, x);
                vhi = _mm512_mask_max_epi64(vhi, m8, vhi, x);
            }
        }
    }
    let ends = (_mm512_reduce_min_epi64(vlo), _mm512_reduce_max_epi64(vhi));
    Some(selected(rest, mask, blocks.len() * 8).fold(ends, |(lo, hi), x| (lo.min(x), hi.max(x))))
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn minmax_f64_avx2(v: &[f64], mask: Option<&[u64]>) -> Option<(f64, f64)> {
    use core::arch::x86_64::{
        _CMP_EQ_OQ, _CMP_UNORD_Q, _mm256_andnot_si256, _mm256_blendv_pd, _mm256_castpd_si256, _mm256_castsi256_pd,
        _mm256_cmp_pd, _mm256_cmpgt_epi64, _mm256_set1_epi64x, _mm256_setzero_pd, _mm256_setzero_si256,
        _mm256_srli_epi64, _mm256_xor_si256,
    };
    if !any_row_selected(mask, v.len()) {
        return None;
    }
    let vnan = _mm256_castsi256_pd(_mm256_set1_epi64x(F8_NAN_BITS as i64));
    let keys = |x: &[f64; 4]| {
        let xd = load256d(x);
        let is_nan = _mm256_cmp_pd::<_CMP_UNORD_Q>(xd, xd);
        let is_zero = _mm256_cmp_pd::<_CMP_EQ_OQ>(xd, _mm256_setzero_pd());
        let bits = _mm256_castpd_si256(_mm256_blendv_pd(xd, vnan, is_nan));
        let bits = _mm256_andnot_si256(_mm256_castpd_si256(is_zero), bits);
        let neg = _mm256_cmpgt_epi64(_mm256_setzero_si256(), bits);
        _mm256_xor_si256(bits, _mm256_srli_epi64::<1>(neg))
    };
    let (lo, hi) = minmax_keys_avx2(v, mask, keys, ak_f8_key);
    Some(f8_extrema_resolve(lo, hi, v, mask))
}

#[inline]
#[target_feature(enable = "avx2")]
fn mul64_const_avx2(a: __m256i, c_lo: __m256i, c_hi: __m256i) -> __m256i {
    use core::arch::x86_64::{_mm256_add_epi64, _mm256_mul_epu32, _mm256_slli_epi64, _mm256_srli_epi64};
    let a_hi = _mm256_srli_epi64::<32>(a);
    let lo_lo = _mm256_mul_epu32(a, c_lo);
    let cross = _mm256_add_epi64(_mm256_mul_epu32(a_hi, c_lo), _mm256_mul_epu32(a, c_hi));
    _mm256_add_epi64(lo_lo, _mm256_slli_epi64::<32>(cross))
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn hash_i64_avx2(h: &mut [u64], v: &[i64], sel: Option<&[u16]>, mix: bool) {
    use core::arch::x86_64::{
        _mm256_or_si256, _mm256_set1_epi64x, _mm256_slli_epi64, _mm256_srli_epi64, _mm256_xor_si256,
    };
    const M1: u64 = 0x9E37_79B9_7F4A_7C15;
    const M2: u64 = 0xBF58_476D_1CE4_E5B9;
    let m1_lo = _mm256_set1_epi64x((M1 & 0xFFFF_FFFF) as i64);
    let m1_hi = _mm256_set1_epi64x((M1 >> 32) as i64);
    let m2_lo = _mm256_set1_epi64x((M2 & 0xFFFF_FFFF) as i64);
    let m2_hi = _mm256_set1_epi64x((M2 >> 32) as i64);
    hash_lanes(h, v, sel, mix, |h: &mut [u64; 4], v: &[i64; 4]| {
        let mut x = load256(v);
        if mix {
            let prev = load256(h);
            let rot = _mm256_or_si256(_mm256_slli_epi64::<5>(prev), _mm256_srli_epi64::<59>(prev));
            x = _mm256_xor_si256(rot, x);
        }
        x = mul64_const_avx2(_mm256_xor_si256(x, _mm256_srli_epi64::<32>(x)), m1_lo, m1_hi);
        x = mul64_const_avx2(_mm256_xor_si256(x, _mm256_srli_epi64::<29>(x)), m2_lo, m2_hi);
        store256(h, _mm256_xor_si256(x, _mm256_srli_epi64::<32>(x)));
    });
}

/// # Safety
/// Caller must ensure the required AVX-512, AVX2, BMI1, BMI2, and POPCNT features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub fn hash_i64_avx512(h: &mut [u64], v: &[i64], sel: Option<&[u16]>, mix: bool) {
    use core::arch::x86_64::{
        _mm512_mullo_epi64, _mm512_rol_epi64, _mm512_set1_epi64, _mm512_srli_epi64, _mm512_xor_si512,
    };
    let m1 = _mm512_set1_epi64(0x9E37_79B9_7F4A_7C15u64 as i64);
    let m2 = _mm512_set1_epi64(0xBF58_476D_1CE4_E5B9u64 as i64);
    hash_lanes(h, v, sel, mix, |h: &mut [u64; 8], v: &[i64; 8]| {
        let mut x = load512(v);
        if mix {
            x = _mm512_xor_si512(_mm512_rol_epi64::<5>(load512(h)), x);
        }
        x = _mm512_mullo_epi64(_mm512_xor_si512(x, _mm512_srli_epi64::<32>(x)), m1);
        x = _mm512_mullo_epi64(_mm512_xor_si512(x, _mm512_srli_epi64::<29>(x)), m2);
        store512(h, _mm512_xor_si512(x, _mm512_srli_epi64::<32>(x)));
    });
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn ht_match16_avx2(ctrl: &[u8; 16], byte: u8) -> u32 {
    use core::arch::x86_64::{_mm_cmpeq_epi8, _mm_movemask_epi8, _mm_set1_epi8};
    _mm_movemask_epi8(_mm_cmpeq_epi8(load128(ctrl), _mm_set1_epi8(byte as i8))) as u32
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn ht_next_occupied_avx2(ctrl: &[u8], pos: usize) -> usize {
    use core::arch::x86_64::{_mm_movemask_epi8, _mm256_movemask_epi8};
    let Some(rest) = ctrl.get(pos..) else {
        return ctrl.len();
    };
    let (blocks, tail) = rest.as_chunks::<32>();
    for (k, block) in blocks.iter().enumerate() {
        let m = _mm256_movemask_epi8(load256(block)) as u32;
        if m != 0 {
            return pos + k * 32 + m.trailing_zeros() as usize;
        }
    }
    let pos2 = pos + blocks.len() * 32;
    if let Some(block) = tail.first_chunk::<16>() {
        let m = _mm_movemask_epi8(load128(block)) as u32;
        if m != 0 {
            return pos2 + m.trailing_zeros() as usize;
        }
        return ht_next_occupied_scalar(ctrl, pos2 + 16);
    }
    ht_next_occupied_scalar(ctrl, pos2)
}

/// # Safety
/// Caller must ensure the required AVX-512, AVX2, BMI1, BMI2, and POPCNT features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub fn ht_next_occupied_avx512(ctrl: &[u8], pos: usize) -> usize {
    use core::arch::x86_64::_mm512_movepi8_mask;
    let Some(rest) = ctrl.get(pos..) else {
        return ctrl.len();
    };
    let (blocks, _) = rest.as_chunks::<64>();
    for (k, block) in blocks.iter().enumerate() {
        let m = _mm512_movepi8_mask(load512(block));
        if m != 0 {
            return pos + k * 64 + m.trailing_zeros() as usize;
        }
    }
    ht_next_occupied_scalar(ctrl, pos + blocks.len() * 64)
}

#[target_feature(enable = "sse4.2")]
pub(super) fn key_lanes_sse42(seeds: [u32; 3], first: u64, rest: &[u8]) -> [u32; 3] {
    super::key_lanes(seeds, first, rest, |c, w| core::arch::x86_64::_mm_crc32_u64(u64::from(c), w) as u32)
}
