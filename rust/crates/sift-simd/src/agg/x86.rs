//! x86_64 SSE4.2, AVX2, and AVX-512 aggregation kernels.

use core::arch::x86_64::{
    __m256d, __m256i, __m512d, _mm256_cmp_pd, _mm256_cmpeq_epi32, _mm256_cmpeq_epi64,
    _mm256_cmpgt_epi32, _mm256_cmpgt_epi64, _mm256_movemask_pd, _mm256_set1_epi32,
    _mm256_set1_epi64x, _mm256_set1_pd, _mm512_cmp_pd_mask, _mm512_cmpeq_epi32_mask,
    _mm512_cmpeq_epi64_mask, _mm512_cmpge_epi32_mask, _mm512_cmpge_epi64_mask,
    _mm512_cmpgt_epi32_mask, _mm512_cmpgt_epi64_mask, _mm512_cmple_epi32_mask,
    _mm512_cmple_epi64_mask, _mm512_cmplt_epi32_mask, _mm512_cmplt_epi64_mask,
    _mm512_cmpneq_epi32_mask, _mm512_cmpneq_epi64_mask, _mm512_set1_epi32, _mm512_set1_epi64,
    _mm512_set1_pd,
};

use super::{
    CmpOp, F8_NAN_BITS, ak_f8_key, any_row_selected, cmp_f64_scalar, cmp_i32_scalar,
    cmp_i64_scalar, cmp_sel, crc32c_hw, f8_extrema_resolve, f64_tail_sum, hash_lanes,
    ht_next_occupied_scalar, in_set_i64_scalar, selected,
};
use crate::blocks::{lanes_word, word_blocks};
use crate::vec_x86::{
    load256, load256d, load512, load512d, movemask32, movemask64, select64, store256, store256d,
    store512, store512d, to_array256,
};

#[inline]
#[target_feature(enable = "sse4.2")]
unsafe fn crc32c_tail_lt8(mut crc: u32, p: *const u8, rem: usize) -> u32 {
    use core::arch::x86_64::{_mm_crc32_u8, _mm_crc32_u16, _mm_crc32_u32};
    // SAFETY: caller guarantees `rem < 8` and `p` has `rem` readable bytes.
    unsafe {
        match rem {
            0 => crc,
            1 => _mm_crc32_u8(crc, *p),
            2 => _mm_crc32_u16(crc, u16::from_le(p.cast::<u16>().read_unaligned())),
            3 => {
                crc = _mm_crc32_u16(crc, u16::from_le(p.cast::<u16>().read_unaligned()));
                _mm_crc32_u8(crc, *p.add(2))
            }
            4 => _mm_crc32_u32(crc, u32::from_le(p.cast::<u32>().read_unaligned())),
            5 => {
                crc = _mm_crc32_u32(crc, u32::from_le(p.cast::<u32>().read_unaligned()));
                _mm_crc32_u8(crc, *p.add(4))
            }
            6 => {
                crc = _mm_crc32_u32(crc, u32::from_le(p.cast::<u32>().read_unaligned()));
                _mm_crc32_u16(crc, u16::from_le(p.add(4).cast::<u16>().read_unaligned()))
            }
            _ => {
                crc = _mm_crc32_u32(crc, u32::from_le(p.cast::<u32>().read_unaligned()));
                crc = _mm_crc32_u16(crc, u16::from_le(p.add(4).cast::<u16>().read_unaligned()));
                _mm_crc32_u8(crc, *p.add(6))
            }
        }
    }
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
pub unsafe fn crc32c_update_sse42(crc: u32, data: &[u8]) -> u32 {
    use core::arch::x86_64::_mm_crc32_u64;
    let rem = data.len();
    let p = data.as_ptr();
    if rem < 8 {
        // SAFETY: `rem < 8` and `p` covers `rem` readable bytes.
        return unsafe { crc32c_tail_lt8(crc, p, rem) };
    }
    if rem < 16 {
        // SAFETY: `8 <= rem < 16` guarantees 8 readable bytes at `p` and `rem - 8` at `p + 8`.
        return unsafe {
            let c = _mm_crc32_u64(
                u64::from(crc),
                u64::from_le(p.cast::<u64>().read_unaligned()),
            );
            crc32c_tail_lt8(c as u32, p.add(8), rem - 8)
        };
    }
    if rem < 24 {
        // SAFETY: `16 <= rem < 24` guarantees 16 readable bytes at `p` and `rem - 16` at `p + 16`.
        return unsafe {
            let mut c = _mm_crc32_u64(
                u64::from(crc),
                u64::from_le(p.cast::<u64>().read_unaligned()),
            );
            c = _mm_crc32_u64(c, u64::from_le(p.add(8).cast::<u64>().read_unaligned()));
            crc32c_tail_lt8(c as u32, p.add(16), rem - 16)
        };
    }
    // SAFETY: SSE4.2 is enabled in this function.
    crc32c_update_sse42_long(crc, data)
}

#[inline(always)]
unsafe fn read_tail_lt8(p: *const u8, rem: usize) -> u64 {
    // SAFETY: caller guarantees `rem < 8` and `p` has `rem` readable bytes.
    unsafe {
        match rem {
            0 => 0,
            1 => u64::from(*p),
            2 => u64::from(u16::from_le(p.cast::<u16>().read_unaligned())),
            3 => {
                u64::from(u16::from_le(p.cast::<u16>().read_unaligned()))
                    | (u64::from(*p.add(2)) << 16)
            }
            4 => u64::from(u32::from_le(p.cast::<u32>().read_unaligned())),
            5 => {
                u64::from(u32::from_le(p.cast::<u32>().read_unaligned()))
                    | (u64::from(*p.add(4)) << 32)
            }
            6 => {
                u64::from(u32::from_le(p.cast::<u32>().read_unaligned()))
                    | (u64::from(u16::from_le(p.add(4).cast::<u16>().read_unaligned())) << 32)
            }
            _ => {
                u64::from(u32::from_le(p.cast::<u32>().read_unaligned()))
                    | (u64::from(u16::from_le(p.add(4).cast::<u16>().read_unaligned())) << 32)
                    | (u64::from(*p.add(6)) << 48)
            }
        }
    }
}

#[inline(always)]
#[target_feature(enable = "sse4.2")]
unsafe fn agg_hash_core_raw(w0: u64, mut p: *const u8, mut rem: usize, total: u32) -> u64 {
    use core::arch::x86_64::_mm_crc32_u64;
    let mut c0 = _mm_crc32_u64(0x9E37_79B9, w0);
    let mut c1 = 0x85EB_CA6Bu64;
    let mut c2 = 0xC2B2_AE35u64;
    // SAFETY: caller guarantees `p` has `rem` readable bytes.
    unsafe {
        while rem >= 24 {
            c1 = _mm_crc32_u64(c1, u64::from_le(p.cast::<u64>().read_unaligned()));
            c2 = _mm_crc32_u64(c2, u64::from_le(p.add(8).cast::<u64>().read_unaligned()));
            c0 = _mm_crc32_u64(c0, u64::from_le(p.add(16).cast::<u64>().read_unaligned()));
            p = p.add(24);
            rem -= 24;
        }
        if rem > 16 {
            c1 = _mm_crc32_u64(c1, u64::from_le(p.cast::<u64>().read_unaligned()));
            c2 = _mm_crc32_u64(c2, u64::from_le(p.add(8).cast::<u64>().read_unaligned()));
            c0 = _mm_crc32_u64(c0, read_tail_lt8(p.add(16), rem - 16));
        } else if rem > 8 {
            c1 = _mm_crc32_u64(c1, u64::from_le(p.cast::<u64>().read_unaligned()));
            let w2 = if rem == 16 {
                u64::from_le(p.add(8).cast::<u64>().read_unaligned())
            } else {
                read_tail_lt8(p.add(8), rem - 8)
            };
            c2 = _mm_crc32_u64(c2, w2);
        } else if rem > 0 {
            let w1 = if rem == 8 {
                u64::from_le(p.cast::<u64>().read_unaligned())
            } else {
                read_tail_lt8(p, rem)
            };
            c1 = _mm_crc32_u64(c1, w1);
        }
    }
    super::hash1(
        ((c1 << 32) | u64::from(c0 as u32))
            ^ c2.wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ u64::from(total),
    )
}

/// 3-lane CRC32C hash core using inline SSE4.2 `_mm_crc32_u64` instructions.
///
/// # Safety
/// Caller must ensure SSE4.2 is supported on the current CPU.
#[inline]
#[target_feature(enable = "sse4.2")]
pub unsafe fn agg_hash_core_sse42(w0: u64, r: &[u8], total: u32) -> u64 {
    // SAFETY: `r` provides `r.len()` readable bytes and SSE4.2 is enabled.
    unsafe { agg_hash_core_raw(w0, r.as_ptr(), r.len(), total) }
}

/// Batched 3-lane CRC32C wide-key hashing using inline SSE4.2 `_mm_crc32_u64` instructions.
///
/// # Safety
/// Caller must ensure SSE4.2 is supported and `off`, `len`, `nulls`, `hash` cover `n` elements
/// with every `(off[k], len[k])` in bounds of `buf`.
#[inline(never)]
#[target_feature(enable = "sse4.2")]
pub unsafe fn wide_batch_hash_sse42(
    buf: *const u8,
    off: *const u32,
    len: *const u32,
    nulls: *const u64,
    hash: *mut u64,
    n: usize,
) {
    use core::arch::x86_64::_mm_crc32_u64;
    const HASH_S0: u64 = 0x9E37_79B9;
    const HASH_S1: u64 = 0x85EB_CA6B;
    const HASH_S2: u64 = 0xC2B2_AE35;
    const FIB64: u64 = 0x9E37_79B9_7F4A_7C15;
    const S2_MIX: u64 = HASH_S2.wrapping_mul(FIB64);
    // SAFETY: caller guarantees pointer bounds and SSE4.2 support.
    unsafe {
        for k in 0..n {
            let start = *off.add(k) as usize;
            let total = *len.add(k);
            let l = total as usize;
            let p = buf.add(start);
            let h = match l {
                8 => {
                    let w0 = u64::from_le(p.cast::<u64>().read_unaligned());
                    let c0 = _mm_crc32_u64(HASH_S0, w0);
                    super::hash1(((HASH_S1 << 32) | u64::from(c0 as u32)) ^ S2_MIX ^ 8)
                }
                16 => {
                    let w0 = u64::from_le(p.cast::<u64>().read_unaligned());
                    let w1 = u64::from_le(p.add(8).cast::<u64>().read_unaligned());
                    let c0 = _mm_crc32_u64(HASH_S0, w0);
                    let c1 = _mm_crc32_u64(HASH_S1, w1);
                    super::hash1(((c1 << 32) | u64::from(c0 as u32)) ^ S2_MIX ^ 16)
                }
                24 => {
                    let w0 = u64::from_le(p.cast::<u64>().read_unaligned());
                    let w1 = u64::from_le(p.add(8).cast::<u64>().read_unaligned());
                    let w2 = u64::from_le(p.add(16).cast::<u64>().read_unaligned());
                    let c0 = _mm_crc32_u64(HASH_S0, w0);
                    let c1 = _mm_crc32_u64(HASH_S1, w1);
                    let c2 = _mm_crc32_u64(HASH_S2, w2);
                    super::hash1(((c1 << 32) | u64::from(c0 as u32)) ^ c2.wrapping_mul(FIB64) ^ 24)
                }
                32 => {
                    let w0 = u64::from_le(p.cast::<u64>().read_unaligned());
                    let w1 = u64::from_le(p.add(8).cast::<u64>().read_unaligned());
                    let w2 = u64::from_le(p.add(16).cast::<u64>().read_unaligned());
                    let w3 = u64::from_le(p.add(24).cast::<u64>().read_unaligned());
                    let c0 = _mm_crc32_u64(_mm_crc32_u64(HASH_S0, w0), w3);
                    let c1 = _mm_crc32_u64(HASH_S1, w1);
                    let c2 = _mm_crc32_u64(HASH_S2, w2);
                    super::hash1(((c1 << 32) | u64::from(c0 as u32)) ^ c2.wrapping_mul(FIB64) ^ 32)
                }
                _ => {
                    if l >= 8 {
                        let w0 = u64::from_le(p.cast::<u64>().read_unaligned());
                        agg_hash_core_raw(w0, p.add(8), l - 8, total)
                    } else {
                        let w0 = read_tail_lt8(p, l);
                        let c0 = _mm_crc32_u64(HASH_S0, w0);
                        super::hash1(
                            ((HASH_S1 << 32) | u64::from(c0 as u32)) ^ S2_MIX ^ u64::from(total),
                        )
                    }
                }
            };
            *hash.add(k) = super::hash1(h ^ *nulls.add(k));
        }
    }
}

/// The `lt` and `eq` words of 64 rows compared `L` at a time.
#[inline(always)]
fn lt_eq_words<T, const L: usize>(
    rows: &[T; 64],
    mut lane: impl FnMut(&[T; L]) -> (u64, u64),
) -> (u64, u64) {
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
        pub unsafe fn $name(out: &mut [u64], v: &[$elem], op: CmpOp, c: $elem) {
            let n = v.len();
            let nw = n.div_ceil(64).min(out.len());
            let vc = $set1(c);
            let mut w = 0usize;
            while w < nw && (w + 1) * 64 <= n {
                let mut word = 0u64;
                for k in 0..64 / $lanes {
                    // SAFETY: `(w + 1) * 64 <= n` guarantees a whole lane group at `w * 64 + k * $lanes`.
                    let vx = load256(unsafe {
                        &*v.as_ptr()
                            .add(w * 64 + k * $lanes)
                            .cast::<[$elem; $lanes]>()
                    });
                    word |=
                        cmp_sel(op, $bits($gt(vc, vx)), $bits($eq(vx, vc)), $full) << (k * $lanes);
                }
                out[w] = word;
                w += 1;
            }
            if w < nw {
                $scalar(&mut out[w..nw], &v[w * 64..], op, c);
            }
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
        #[target_feature(
            enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt"
        )]
        pub unsafe fn $name(out: &mut [u64], v: &[$elem], op: CmpOp, c: $elem) {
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
            word_blocks(
                v,
                out,
                |rows, slot| *slot = lanes_word(rows, lane),
                |v, out| $scalar(out, v, op, c),
            );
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
        pub unsafe fn $name(out: &mut [u64], v: &[f64], op: CmpOp, c: f64) {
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
            word_blocks(v, out, block, |v, out| cmp_f64_scalar(out, v, op, c));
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

cmp_f64!(
    cmp_f64_avx2,
    "avx2,bmi1,bmi2,popcnt",
    4,
    0xF,
    _mm256_set1_pd,
    load256d,
    cmp_pd256
);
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
    use core::arch::x86_64::{
        _mm256_cmpeq_epi64, _mm256_or_si256, _mm256_set1_epi64x, _mm256_setzero_si256,
    };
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
    word_blocks(
        v,
        out,
        |rows, slot| *slot = lanes_word(rows, lane),
        |v, out| in_set_i64_scalar(out, v, set),
    );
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
        u64::from(set.iter().fold(0u8, |m, &s| {
            m | _mm512_cmpeq_epi64_mask(vx, _mm512_set1_epi64(s))
        }))
    };
    word_blocks(
        v,
        out,
        |rows, slot| *slot = lanes_word(rows, lane),
        |v, out| in_set_i64_scalar(out, v, set),
    );
}

#[inline]
#[target_feature(enable = "avx2")]
fn lanes64_mask4_avx2(m4: u32) -> __m256i {
    use core::arch::x86_64::{
        _mm256_and_si256, _mm256_cmpeq_epi64, _mm256_set1_epi64x, _mm256_setr_epi64x,
    };
    let bits = _mm256_setr_epi64x(1, 2, 4, 8);
    _mm256_cmpeq_epi64(
        _mm256_and_si256(_mm256_set1_epi64x(i64::from(m4)), bits),
        bits,
    )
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
        total = total
            .wrapping_add(lo)
            .wrapping_add(hi << 32)
            .wrapping_sub(neg << 64);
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
        _mm256_add_epi64, _mm256_and_si256, _mm256_set1_epi64x, _mm256_setzero_si256,
        _mm256_srli_epi64,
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
        [lo, hi, neg].map(|acc| {
            to_array256::<u64, 4>(acc)
                .iter()
                .map(|&x| u128::from(x))
                .sum()
        })
    })
}

/// # Safety
/// Caller must ensure the required AVX-512, AVX2, BMI1, BMI2, and POPCNT features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub unsafe fn sum_i64_avx512(v: &[i64], mask: Option<&[u64]>) -> i128 {
    use core::arch::x86_64::{
        _mm512_add_epi64, _mm512_and_si512, _mm512_maskz_loadu_epi64, _mm512_reduce_add_epi64,
        _mm512_set1_epi64, _mm512_setzero_si512, _mm512_srli_epi64,
    };
    let lo32 = _mm512_set1_epi64(0xFFFF_FFFF);
    sum_i64_limbs(v, mask, |from, chunk: &[[i64; 8]]| {
        let [mut lo, mut hi, mut neg] = [_mm512_setzero_si512(); 3];
        for (k, lanes) in chunk.iter().enumerate() {
            let x = match mask {
                None => load512(lanes),
                // SAFETY: `lanes` is 8 readable `i64`s.
                Some(m) => unsafe {
                    _mm512_maskz_loadu_epi64(mask_bits(m, from + k * 8, 8) as u8, lanes.as_ptr())
                },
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
    use core::arch::x86_64::{
        _mm256_add_pd, _mm256_and_pd, _mm256_castsi256_pd, _mm256_setzero_pd,
    };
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
pub unsafe fn sum_f64_avx512(v: &[f64], mask: Option<&[u64]>, init: f64) -> f64 {
    use core::arch::x86_64::{_mm512_add_pd, _mm512_maskz_loadu_pd, _mm512_setzero_pd};
    let (blocks, rest) = v.as_chunks::<8>();
    let mut acc = _mm512_setzero_pd();
    for (k, block) in blocks.iter().enumerate() {
        let x = match mask {
            None => load512d(block),
            // SAFETY: `block` is 8 readable `f64`s.
            Some(m) => unsafe {
                _mm512_maskz_loadu_pd(mask_bits(m, k * 8, 8) as u8, block.as_ptr())
            },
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
    let lo = to_array256::<i64, 4>(vlo)
        .into_iter()
        .fold(i64::MAX, i64::min);
    let hi = to_array256::<i64, 4>(vhi)
        .into_iter()
        .fold(i64::MIN, i64::max);
    selected(rest, mask, v.len() - rest.len())
        .map(key)
        .fold((lo, hi), |(lo, hi), k| (lo.min(k), hi.max(k)))
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn minmax_i64_avx2(v: &[i64], mask: Option<&[u64]>) -> Option<(i64, i64)> {
    any_row_selected(mask, v.len()).then(|| minmax_keys_avx2(v, mask, |x| load256(x), |x| x))
}

/// # Safety
/// Caller must ensure the required AVX-512, AVX2, BMI1, BMI2, and POPCNT features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub unsafe fn minmax_i64_avx512(v: &[i64], mask: Option<&[u64]>) -> Option<(i64, i64)> {
    use core::arch::x86_64::{
        _mm512_loadu_si512, _mm512_mask_max_epi64, _mm512_mask_min_epi64, _mm512_max_epi64,
        _mm512_min_epi64, _mm512_reduce_max_epi64, _mm512_reduce_min_epi64, _mm512_set1_epi64,
    };
    let n = v.len();
    if !any_row_selected(mask, n) {
        return None;
    }
    let mut vlo = _mm512_set1_epi64(i64::MAX);
    let mut vhi = _mm512_set1_epi64(i64::MIN);
    let mut i = 0usize;
    while i + 8 <= n {
        // SAFETY: `i + 8 <= n` guarantees 8 `i64`s are readable in `v`.
        let x = unsafe { _mm512_loadu_si512(v.as_ptr().add(i).cast()) };
        match mask {
            None => {
                vlo = _mm512_min_epi64(vlo, x);
                vhi = _mm512_max_epi64(vhi, x);
            }
            Some(m) => {
                let m8 = ((m[i >> 6] >> (i & 63)) & 0xFF) as u8;
                vlo = _mm512_mask_min_epi64(vlo, m8, vlo, x);
                vhi = _mm512_mask_max_epi64(vhi, m8, vhi, x);
            }
        }
        i += 8;
    }
    let ends = (_mm512_reduce_min_epi64(vlo), _mm512_reduce_max_epi64(vhi));
    Some(selected(&v[i..], mask, i).fold(ends, |(lo, hi), x| (lo.min(x), hi.max(x))))
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn minmax_f64_avx2(v: &[f64], mask: Option<&[u64]>) -> Option<(f64, f64)> {
    use core::arch::x86_64::{
        _CMP_EQ_OQ, _CMP_UNORD_Q, _mm256_andnot_si256, _mm256_blendv_pd, _mm256_castpd_si256,
        _mm256_castsi256_pd, _mm256_cmp_pd, _mm256_cmpgt_epi64, _mm256_set1_epi64x,
        _mm256_setzero_pd, _mm256_setzero_si256, _mm256_srli_epi64, _mm256_xor_si256,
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
    use core::arch::x86_64::{
        _mm256_add_epi64, _mm256_mul_epu32, _mm256_slli_epi64, _mm256_srli_epi64,
    };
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
        x = mul64_const_avx2(
            _mm256_xor_si256(x, _mm256_srli_epi64::<32>(x)),
            m1_lo,
            m1_hi,
        );
        x = mul64_const_avx2(
            _mm256_xor_si256(x, _mm256_srli_epi64::<29>(x)),
            m2_lo,
            m2_hi,
        );
        store256(h, _mm256_xor_si256(x, _mm256_srli_epi64::<32>(x)));
    });
}

/// # Safety
/// Caller must ensure the required AVX-512, AVX2, BMI1, BMI2, and POPCNT features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub fn hash_i64_avx512(h: &mut [u64], v: &[i64], sel: Option<&[u16]>, mix: bool) {
    use core::arch::x86_64::{
        _mm512_mullo_epi64, _mm512_rol_epi64, _mm512_set1_epi64, _mm512_srli_epi64,
        _mm512_xor_si512,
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
pub unsafe fn ht_match16_avx2(ctrl: &[u8; 16], byte: u8) -> u32 {
    use core::arch::x86_64::{
        __m128i, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_set1_epi8,
    };
    // SAFETY: `ctrl` is a 16-byte array.
    let v = unsafe { _mm_loadu_si128(ctrl.as_ptr().cast::<__m128i>()) };
    _mm_movemask_epi8(_mm_cmpeq_epi8(v, _mm_set1_epi8(byte as i8))) as u32
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn ht_next_occupied_avx2(ctrl: &[u8], mut pos: usize) -> usize {
    use core::arch::x86_64::{
        __m128i, __m256i, _mm_loadu_si128, _mm_movemask_epi8, _mm256_loadu_si256,
        _mm256_movemask_epi8,
    };
    let len = ctrl.len();
    while pos + 32 <= len {
        // SAFETY: `pos + 32 <= len` guarantees 32 bytes are readable in `ctrl`.
        let m = _mm256_movemask_epi8(unsafe {
            _mm256_loadu_si256(ctrl.as_ptr().add(pos).cast::<__m256i>())
        }) as u32;
        if m != 0 {
            return pos + m.trailing_zeros() as usize;
        }
        pos += 32;
    }
    while pos + 16 <= len {
        // SAFETY: `pos + 16 <= len` guarantees 16 bytes are readable in `ctrl`.
        let m =
            _mm_movemask_epi8(unsafe { _mm_loadu_si128(ctrl.as_ptr().add(pos).cast::<__m128i>()) })
                as u32;
        if m != 0 {
            return pos + m.trailing_zeros() as usize;
        }
        pos += 16;
    }
    ht_next_occupied_scalar(ctrl, pos)
}

/// # Safety
/// Caller must ensure the required AVX-512, AVX2, BMI1, BMI2, and POPCNT features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub unsafe fn ht_next_occupied_avx512(ctrl: &[u8], mut pos: usize) -> usize {
    use core::arch::x86_64::{_mm512_loadu_si512, _mm512_movepi8_mask};
    let len = ctrl.len();
    while pos + 64 <= len {
        // SAFETY: `pos + 64 <= len` guarantees 64 bytes are readable in `ctrl`.
        let m = _mm512_movepi8_mask(unsafe { _mm512_loadu_si512(ctrl.as_ptr().add(pos).cast()) });
        if m != 0 {
            return pos + m.trailing_zeros() as usize;
        }
        pos += 64;
    }
    ht_next_occupied_scalar(ctrl, pos)
}

#[target_feature(enable = "sse4.2")]
pub(super) fn key_lanes_sse42(seeds: [u32; 3], first: u64, rest: &[u8]) -> [u32; 3] {
    super::key_lanes(seeds, first, rest, |c, w| {
        core::arch::x86_64::_mm_crc32_u64(u64::from(c), w) as u32
    })
}
