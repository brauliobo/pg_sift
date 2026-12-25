//! HyperLogLog register merge, zero-count, and 6-bit LSB-first pack/unpack kernels.

#[cfg(all(
    not(feature = "simd-none"),
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
use crate::blocks::map_chunks;
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
use crate::vec_neon::{count_lanes, load_u8, store_u8};
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
use crate::vec_x86::{load128, load256, load512, store256, store512, sum_chunks};

#[inline(always)]
fn reg6(packed: &[u8], i: usize) -> u8 {
    let bit = i * 6;
    let byte = bit >> 3;
    let mut w = u16::from(packed[byte]);
    if byte + 1 < packed.len() {
        w |= u16::from(packed[byte + 1]) << 8;
    }
    ((w >> (bit & 7)) & 0x3F) as u8
}

// ---------------------------------------------------------------------------
// Scalar reference kernels
// ---------------------------------------------------------------------------

pub fn hll_merge_max_scalar(dst: &mut [u8], src: &[u8]) {
    let n = dst.len().min(src.len());
    for i in 0..n {
        if src[i] > dst[i] {
            dst[i] = src[i];
        }
    }
}

pub fn hll_count_zeros_scalar(regs: &[u8]) -> u32 {
    let mut z = 0u32;
    for &r in regs {
        z += u32::from(r == 0);
    }
    z
}

pub fn hll_pack_6bit_scalar(dst: &mut [u8], src: &[u8]) {
    let out_len = (src.len() * 6).div_ceil(8).min(dst.len());
    for b in &mut dst[..out_len] {
        *b = 0;
    }
    for (i, &r) in src.iter().enumerate() {
        let bit = i * 6;
        let byte = bit >> 3;
        if byte >= out_len {
            break;
        }
        let v = u16::from(r & 0x3F) << (bit & 7);
        dst[byte] |= v as u8;
        if byte + 1 < out_len {
            dst[byte + 1] |= (v >> 8) as u8;
        }
    }
}

pub fn hll_unpack_6bit_scalar(dst: &mut [u8], packed: &[u8]) {
    for (i, d) in dst.iter_mut().enumerate() {
        let byte = (i * 6) >> 3;
        if byte >= packed.len() {
            *d = 0;
        } else {
            *d = reg6(packed, i);
        }
    }
}

pub fn hll_merge_packed6_scalar(dst: &mut [u8], packed: &[u8]) {
    for (i, d) in dst.iter_mut().enumerate() {
        let byte = (i * 6) >> 3;
        if byte >= packed.len() {
            break;
        }
        let v = reg6(packed, i);
        if v > *d {
            *d = v;
        }
    }
}

// ---------------------------------------------------------------------------
// Packed 6-bit blocks
// ---------------------------------------------------------------------------

/// Unpacks `OUT` registers per step from the `OUT * 3 / 4` packed bytes at the head of a `READ`-byte load, and
/// leaves the registers past the last full step to `tail`.
#[cfg(all(
    not(feature = "simd-none"),
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[inline(always)]
fn packed6_blocks<const OUT: usize, const READ: usize>(
    dst: &mut [u8],
    packed: &[u8],
    mut block: impl FnMut(&mut [u8; OUT], &[u8; READ]),
    tail: impl FnOnce(&mut [u8], &[u8]),
) {
    let mut i = 0usize;
    let mut o = 0usize;
    while let Some(d) = dst.get_mut(i..).and_then(<[u8]>::first_chunk_mut)
        && let Some(p) = packed.get(o..).and_then(<[u8]>::first_chunk)
    {
        block(d, p);
        i += OUT;
        o += OUT * 3 / 4;
    }
    if i < dst.len() {
        tail(&mut dst[i..], &packed[o..]);
    }
}

/// 32 registers from 24 packed bytes.
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[inline]
#[target_feature(enable = "avx2")]
fn unpack6_avx2(p: &[u8; 24]) -> core::arch::x86_64::__m256i {
    use core::arch::x86_64::{
        _mm_srli_si128, _mm256_and_si256, _mm256_castsi128_si256, _mm256_inserti128_si256,
        _mm256_or_si256, _mm256_set1_epi32, _mm256_setr_epi8, _mm256_shuffle_epi8,
        _mm256_slli_epi32,
    };
    let shuf = _mm256_setr_epi8(
        0, 1, 2, -1, 3, 4, 5, -1, 6, 7, 8, -1, 9, 10, 11, -1, 0, 1, 2, -1, 3, 4, 5, -1, 6, 7, 8,
        -1, 9, 10, 11, -1,
    );
    let m0 = _mm256_set1_epi32(0x0000_003F);
    let m1 = _mm256_set1_epi32(0x0000_3F00);
    let m2 = _mm256_set1_epi32(0x003F_0000);
    let m3 = _mm256_set1_epi32(0x3F00_0000);
    let (Some(lo), Some(hi)) = (p.first_chunk::<16>(), p.last_chunk::<16>()) else {
        unreachable!("24 bytes hold two 16-byte windows")
    };
    let w = _mm256_shuffle_epi8(
        _mm256_inserti128_si256::<1>(
            _mm256_castsi128_si256(load128(lo)),
            _mm_srli_si128::<4>(load128(hi)),
        ),
        shuf,
    );
    let r0 = _mm256_and_si256(w, m0);
    let r1 = _mm256_and_si256(_mm256_slli_epi32::<2>(w), m1);
    let r2 = _mm256_and_si256(_mm256_slli_epi32::<4>(w), m2);
    let r3 = _mm256_and_si256(_mm256_slli_epi32::<6>(w), m3);
    _mm256_or_si256(_mm256_or_si256(r0, r1), _mm256_or_si256(r2, r3))
}

/// 16 registers from the first 12 of 16 packed bytes.
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
#[inline]
#[target_feature(enable = "neon")]
fn unpack6_neon(p: &[u8; 16]) -> core::arch::aarch64::uint8x16_t {
    use core::arch::aarch64::{
        vandq_u32, vdupq_n_u32, vorrq_u32, vqtbl1q_u8, vreinterpretq_u8_u32, vreinterpretq_u32_u8,
        vshlq_n_u32,
    };
    const SHUF: [u8; 16] = [0, 1, 2, 255, 3, 4, 5, 255, 6, 7, 8, 255, 9, 10, 11, 255];
    let w = vreinterpretq_u32_u8(vqtbl1q_u8(load_u8(p), load_u8(&SHUF)));
    let r0 = vandq_u32(w, vdupq_n_u32(0x0000_003F));
    let r1 = vandq_u32(vshlq_n_u32::<2>(w), vdupq_n_u32(0x0000_3F00));
    let r2 = vandq_u32(vshlq_n_u32::<4>(w), vdupq_n_u32(0x003F_0000));
    let r3 = vandq_u32(vshlq_n_u32::<6>(w), vdupq_n_u32(0x3F00_0000));
    vreinterpretq_u8_u32(vorrq_u32(vorrq_u32(r0, r1), vorrq_u32(r2, r3)))
}

// ---------------------------------------------------------------------------
// x86_64 AVX2 / AVX-512 kernels
// ---------------------------------------------------------------------------

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn hll_merge_max_avx2(dst: &mut [u8], src: &[u8]) {
    use core::arch::x86_64::_mm256_max_epu8;
    let block =
        |s: &[u8; 32], d: &mut [u8; 32]| store256(d, _mm256_max_epu8(load256(d), load256(s)));
    map_chunks(src, dst, block, |s, d| hll_merge_max_scalar(d, s));
}

/// # Safety
/// Caller must ensure the required AVX-512, AVX2, BMI1, BMI2, and POPCNT features are supported on the current CPU.
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub unsafe fn hll_merge_max_avx512(dst: &mut [u8], src: &[u8]) {
    use core::arch::x86_64::_mm512_max_epu8;
    let block =
        |s: &[u8; 64], d: &mut [u8; 64]| store512(d, _mm512_max_epu8(load512(d), load512(s)));
    map_chunks(src, dst, block, |s, d| hll_merge_max_scalar(d, s));
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn hll_count_zeros_avx2(regs: &[u8]) -> u32 {
    use core::arch::x86_64::{_mm256_cmpeq_epi8, _mm256_movemask_epi8, _mm256_setzero_si256};
    let zero = _mm256_setzero_si256();
    let block = |v: &[u8; 32]| {
        (_mm256_movemask_epi8(_mm256_cmpeq_epi8(load256(v), zero)) as u32).count_ones()
    };
    sum_chunks(regs, block, hll_count_zeros_scalar)
}

/// # Safety
/// Caller must ensure the required AVX-512, AVX2, BMI1, BMI2, and POPCNT features are supported on the current CPU.
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub unsafe fn hll_count_zeros_avx512(regs: &[u8]) -> u32 {
    use core::arch::x86_64::{_mm512_cmpeq_epi8_mask, _mm512_setzero_si512};
    let zero = _mm512_setzero_si512();
    sum_chunks(
        regs,
        |v: &[u8; 64]| _mm512_cmpeq_epi8_mask(load512(v), zero).count_ones(),
        hll_count_zeros_scalar,
    )
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn hll_pack_6bit_avx2(dst: &mut [u8], src: &[u8]) {
    use core::arch::x86_64::{
        __m256i, _mm_cvtsi128_si64, _mm_extract_epi32, _mm256_and_si256, _mm256_castsi256_si128,
        _mm256_extracti128_si256, _mm256_loadu_si256, _mm256_or_si256, _mm256_set1_epi32,
        _mm256_setr_epi8, _mm256_shuffle_epi8, _mm256_srli_epi32,
    };
    let shuf = _mm256_setr_epi8(
        0, 1, 2, 4, 5, 6, 8, 9, 10, 12, 13, 14, -1, -1, -1, -1, 0, 1, 2, 4, 5, 6, 8, 9, 10, 12, 13,
        14, -1, -1, -1, -1,
    );
    let m0 = _mm256_set1_epi32(0x0000_003F);
    let m1 = _mm256_set1_epi32(0x0000_3F00);
    let m2 = _mm256_set1_epi32(0x003F_0000);
    let m3 = _mm256_set1_epi32(0x3F00_0000);

    let mut i = 0usize;
    let mut o = 0usize;
    while i + 32 <= src.len() && o + 24 <= dst.len() {
        // SAFETY: `i + 32 <= src.len()` guarantees 32 bytes are readable in `src`.
        let w = unsafe { _mm256_loadu_si256(src.as_ptr().add(i).cast::<__m256i>()) };
        let p0 = _mm256_and_si256(w, m0);
        let p1 = _mm256_srli_epi32::<2>(_mm256_and_si256(w, m1));
        let p2 = _mm256_srli_epi32::<4>(_mm256_and_si256(w, m2));
        let p3 = _mm256_srli_epi32::<6>(_mm256_and_si256(w, m3));
        let pk = _mm256_shuffle_epi8(
            _mm256_or_si256(_mm256_or_si256(p0, p1), _mm256_or_si256(p2, p3)),
            shuf,
        );
        let lo = _mm256_castsi256_si128(pk);
        let hi = _mm256_extracti128_si256::<1>(pk);
        let lo0 = _mm_cvtsi128_si64(lo) as u64;
        let lo1 = _mm_extract_epi32::<2>(lo) as u32;
        let hi0 = _mm_cvtsi128_si64(hi) as u64;
        let hi1 = _mm_extract_epi32::<2>(hi) as u32;

        dst[o..o + 8].copy_from_slice(&lo0.to_le_bytes());
        dst[o + 8..o + 12].copy_from_slice(&lo1.to_le_bytes());
        dst[o + 12..o + 20].copy_from_slice(&hi0.to_le_bytes());
        dst[o + 20..o + 24].copy_from_slice(&hi1.to_le_bytes());
        i += 32;
        o += 24;
    }
    if i < src.len() {
        hll_pack_6bit_scalar(&mut dst[o..], &src[i..]);
    }
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn hll_unpack_6bit_avx2(dst: &mut [u8], packed: &[u8]) {
    packed6_blocks(
        dst,
        packed,
        |d: &mut [u8; 32], p| store256(d, unpack6_avx2(p)),
        hll_unpack_6bit_scalar,
    );
}

/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub unsafe fn hll_merge_packed6_avx2(dst: &mut [u8], packed: &[u8]) {
    use core::arch::x86_64::_mm256_max_epu8;
    let block =
        |d: &mut [u8; 32], p: &[u8; 24]| store256(d, _mm256_max_epu8(load256(d), unpack6_avx2(p)));
    packed6_blocks(dst, packed, block, hll_merge_packed6_scalar);
}

// ---------------------------------------------------------------------------
// AArch64 NEON kernels
// ---------------------------------------------------------------------------

/// # Safety
/// Caller must ensure the required AArch64 NEON/CRC features are supported on the current CPU.
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
#[inline(never)]
#[target_feature(enable = "neon")]
pub unsafe fn hll_merge_max_neon(dst: &mut [u8], src: &[u8]) {
    use core::arch::aarch64::vmaxq_u8;
    let block = |s: &[u8; 16], d: &mut [u8; 16]| store_u8(d, vmaxq_u8(load_u8(d), load_u8(s)));
    map_chunks(src, dst, block, |s, d| hll_merge_max_scalar(d, s));
}

/// # Safety
/// Caller must ensure the required AArch64 NEON/CRC features are supported on the current CPU.
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
#[inline(never)]
#[target_feature(enable = "neon")]
pub unsafe fn hll_count_zeros_neon(regs: &[u8]) -> u32 {
    use core::arch::aarch64::{vceqq_u8, vdupq_n_u8};
    let zero = vdupq_n_u8(0);
    let (blocks, rest) = regs.as_chunks::<16>();
    count_lanes(blocks, |v| vceqq_u8(v, zero)) + hll_count_zeros_scalar(rest)
}

/// # Safety
/// Caller must ensure the required AArch64 NEON/CRC features are supported on the current CPU.
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
#[inline(never)]
#[target_feature(enable = "neon")]
pub unsafe fn hll_pack_6bit_neon(dst: &mut [u8], src: &[u8]) {
    use core::arch::aarch64::{
        vandq_u32, vdupq_n_u32, vgetq_lane_u32, vgetq_lane_u64, vld1q_u8, vorrq_u32, vqtbl1q_u8,
        vreinterpretq_u8_u32, vreinterpretq_u32_u8, vreinterpretq_u64_u8, vshrq_n_u32,
    };
    static SHUF: [u8; 16] = [0, 1, 2, 4, 5, 6, 8, 9, 10, 12, 13, 14, 255, 255, 255, 255];
    // SAFETY: `SHUF` has 16 bytes.
    let shuf = unsafe { vld1q_u8(SHUF.as_ptr()) };
    let m0 = vdupq_n_u32(0x0000_003F);
    let m1 = vdupq_n_u32(0x0000_3F00);
    let m2 = vdupq_n_u32(0x003F_0000);
    let m3 = vdupq_n_u32(0x3F00_0000);

    let mut i = 0usize;
    let mut o = 0usize;
    while i + 16 <= src.len() && o + 12 <= dst.len() {
        // SAFETY: `i + 16 <= src.len()`.
        let w = unsafe { vreinterpretq_u32_u8(vld1q_u8(src.as_ptr().add(i))) };
        let p0 = vandq_u32(w, m0);
        let p1 = vshrq_n_u32::<2>(vandq_u32(w, m1));
        let p2 = vshrq_n_u32::<4>(vandq_u32(w, m2));
        let p3 = vshrq_n_u32::<6>(vandq_u32(w, m3));
        let pk = vqtbl1q_u8(
            vreinterpretq_u8_u32(vorrq_u32(vorrq_u32(p0, p1), vorrq_u32(p2, p3))),
            shuf,
        );
        let lo0 = vgetq_lane_u64::<0>(vreinterpretq_u64_u8(pk));
        let lo1 = vgetq_lane_u32::<2>(vreinterpretq_u32_u8(pk));
        dst[o..o + 8].copy_from_slice(&lo0.to_le_bytes());
        dst[o + 8..o + 12].copy_from_slice(&lo1.to_le_bytes());
        i += 16;
        o += 12;
    }
    if i < src.len() {
        hll_pack_6bit_scalar(&mut dst[o..], &src[i..]);
    }
}

/// # Safety
/// Caller must ensure the required AArch64 NEON/CRC features are supported on the current CPU.
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
#[inline(never)]
#[target_feature(enable = "neon")]
pub unsafe fn hll_unpack_6bit_neon(dst: &mut [u8], packed: &[u8]) {
    packed6_blocks(
        dst,
        packed,
        |d: &mut [u8; 16], p| store_u8(d, unpack6_neon(p)),
        hll_unpack_6bit_scalar,
    );
}

/// # Safety
/// Caller must ensure the required AArch64 NEON/CRC features are supported on the current CPU.
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
#[inline(never)]
#[target_feature(enable = "neon")]
pub unsafe fn hll_merge_packed6_neon(dst: &mut [u8], packed: &[u8]) {
    use core::arch::aarch64::vmaxq_u8;
    let block = |d: &mut [u8; 16], p: &[u8; 16]| store_u8(d, vmaxq_u8(load_u8(d), unpack6_neon(p)));
    packed6_blocks(dst, packed, block, hll_merge_packed6_scalar);
}

// ---------------------------------------------------------------------------
// Public dispatched wrappers
// ---------------------------------------------------------------------------

pub fn hll_merge_max(dst: &mut [u8], src: &[u8]) {
    dispatch!(
        hll_merge_max_scalar(dst, src),
        x86 use_avx512 => hll_merge_max_avx512,
        x86 use_avx2 => hll_merge_max_avx2,
        neon use_neon => hll_merge_max_neon
    )
}

pub fn hll_count_zeros(regs: &[u8]) -> u32 {
    dispatch!(
        hll_count_zeros_scalar(regs),
        x86 use_avx512 => hll_count_zeros_avx512,
        x86 use_avx2 => hll_count_zeros_avx2,
        neon use_neon => hll_count_zeros_neon
    )
}

pub fn hll_pack_6bit(dst: &mut [u8], src: &[u8]) {
    dispatch!(
        hll_pack_6bit_scalar(dst, src),
        x86 use_avx2 => hll_pack_6bit_avx2,
        neon use_neon => hll_pack_6bit_neon
    )
}

pub fn hll_unpack_6bit(dst: &mut [u8], packed: &[u8]) {
    dispatch!(
        hll_unpack_6bit_scalar(dst, packed),
        x86 use_avx2 => hll_unpack_6bit_avx2,
        neon use_neon => hll_unpack_6bit_neon
    )
}

pub fn hll_merge_packed6(dst: &mut [u8], packed: &[u8]) {
    dispatch!(
        hll_merge_packed6_scalar(dst, packed),
        x86 use_avx2 => hll_merge_packed6_avx2,
        neon use_neon => hll_merge_packed6_neon
    )
}
