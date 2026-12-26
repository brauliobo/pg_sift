//! AVX2 and NEON leaf kernels for `col/like` substring search, replacing
//! `src/col/like/{x86.c,neon.c}`.

#[cfg(all(
    not(feature = "simd-none"),
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
use crate::shred::{FindPreflight, like_find_preflight, sift_like_verify, verify_or_fallback};
use crate::shred::{SiftLikeNeedle, sift_like_find_scalar};
#[cfg(not(all(not(feature = "simd-none"), target_arch = "x86_64")))]
use crate::shred::{like_fold_ascii_scalar, like_has_high_scalar};
#[cfg(not(all(not(feature = "simd-none"), target_arch = "aarch64")))]
use crate::shred::{
    like_fold_ascii_scalar as neon_fold_fallback, like_has_high_scalar as neon_high_fallback,
};

#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[inline(never)]
#[target_feature(enable = "avx2")]
unsafe fn find_sse2_avx2(nd: *const SiftLikeNeedle, hay: *const u8, hlen: usize) -> i64 {
    use core::arch::x86_64::{
        __m128i, _mm_and_si128, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_or_si128,
        _mm_set1_epi8,
    };

    // SAFETY: caller guarantees valid `nd` and `hay[..hlen]`.
    let n = unsafe { &*nd };
    let m = n.len as usize;
    if hlen < m + 15 {
        // SAFETY: forwards valid `nd`, `hay`, `hlen`.
        return unsafe { sift_like_find_scalar(nd, hay, hlen) };
    }
    // SAFETY: `hlen >= m + 15` so both 16-byte loads lie in `hay[..hlen]`.
    unsafe {
        let vf = _mm_set1_epi8(n.first as i8);
        let vl = _mm_set1_epi8(n.last as i8);
        let of = _mm_set1_epi8(n.first_or as i8);
        let ol = _mm_set1_epi8(n.last_or as i8);
        let a = _mm_loadu_si128(hay.cast::<__m128i>());
        let b = _mm_loadu_si128(hay.add(m - 1).cast::<__m128i>());
        let mut mask = _mm_movemask_epi8(_mm_and_si128(
            _mm_cmpeq_epi8(_mm_or_si128(a, of), vf),
            _mm_cmpeq_epi8(_mm_or_si128(b, ol), vl),
        )) as u32;
        while mask != 0 {
            let p = mask.trailing_zeros() as usize;
            if sift_like_verify(nd, hay.add(p)) {
                return p as i64;
            }
            mask &= mask - 1;
        }
        let r = sift_like_find_scalar(nd, hay.add(16), hlen - 16);
        if r < 0 { -1 } else { 16 + r }
    }
}

/// # Safety
/// Caller must ensure AVX2 is supported on the CPU; `nd` valid; `hay` valid for `hlen` bytes.
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[inline(never)]
#[target_feature(enable = "avx2")]
pub unsafe extern "C" fn sift_like_find_avx2(
    nd: *const SiftLikeNeedle,
    hay: *const u8,
    hlen: usize,
) -> i64 {
    use core::arch::x86_64::{
        __m256i, _mm256_and_si256, _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_movemask_epi8,
        _mm256_or_si256, _mm256_set1_epi8,
    };

    // SAFETY: caller guarantees valid `nd` and `hay[..hlen]`.
    let FindPreflight::Search(n) = (unsafe { like_find_preflight(nd, hay, hlen) }) else {
        // SAFETY: re-run preflight fast-path return value.
        return match unsafe { like_find_preflight(nd, hay, hlen) } {
            FindPreflight::Done(r) => r,
            FindPreflight::Search(_) => -1,
        };
    };
    let m = n.len as usize;
    let (mut i, mut spent) = (0usize, 0usize);
    // SAFETY: AVX2 enabled; loop condition guarantees both 32-byte loads lie in `hay[..hlen]`.
    unsafe {
        let (vf, vl) = (
            _mm256_set1_epi8(n.first as i8),
            _mm256_set1_epi8(n.last as i8),
        );
        let (of, ol) = (
            _mm256_set1_epi8(n.first_or as i8),
            _mm256_set1_epi8(n.last_or as i8),
        );
        while i + m - 1 + 32 <= hlen {
            let a = _mm256_loadu_si256(hay.add(i).cast::<__m256i>());
            let b = _mm256_loadu_si256(hay.add(i + m - 1).cast::<__m256i>());
            let mut mask = _mm256_movemask_epi8(_mm256_and_si256(
                _mm256_cmpeq_epi8(_mm256_or_si256(a, of), vf),
                _mm256_cmpeq_epi8(_mm256_or_si256(b, ol), vl),
            )) as u32;
            while mask != 0 {
                let p = mask.trailing_zeros() as usize;
                if let Some(res) = verify_or_fallback(nd, hay, hlen, i, i + p, m, &mut spent) {
                    return res;
                }
                mask &= mask - 1;
            }
            i += 32;
        }
        let r = find_sse2_avx2(nd, hay.add(i), hlen - i);
        if r < 0 { -1 } else { i as i64 + r }
    }
}

/// # Safety
/// `nd` must be valid; `hay` valid for `hlen` bytes.
#[cfg(not(all(not(feature = "simd-none"), target_arch = "x86_64")))]
pub unsafe extern "C" fn sift_like_find_avx2(
    nd: *const SiftLikeNeedle,
    hay: *const u8,
    hlen: usize,
) -> i64 {
    // SAFETY: forwards valid pointers to scalar fallback.
    unsafe { sift_like_find_scalar(nd, hay, hlen) }
}

/// # Safety
/// Caller must ensure AVX2 is supported on the CPU; `p` must hold `len` readable bytes.
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[inline(never)]
#[target_feature(enable = "avx2")]
pub unsafe extern "C" fn sift_like_has_high_avx2(p: *const u8, len: usize) -> bool {
    use core::arch::x86_64::{__m256i, _mm256_loadu_si256, _mm256_movemask_epi8};

    if len == 0 || p.is_null() {
        return false;
    }
    let mut i = 0usize;
    // SAFETY: AVX2 enabled; `i + 32 <= len` ensures load stays in bounds.
    unsafe {
        while i + 32 <= len {
            if _mm256_movemask_epi8(_mm256_loadu_si256(p.add(i).cast::<__m256i>())) != 0 {
                return true;
            }
            i += 32;
        }
        while i < len {
            if (*p.add(i) & 0x80) != 0 {
                return true;
            }
            i += 1;
        }
    }
    false
}

/// # Safety
/// `p` must hold `len` readable bytes.
#[cfg(not(all(not(feature = "simd-none"), target_arch = "x86_64")))]
pub unsafe extern "C" fn sift_like_has_high_avx2(p: *const u8, len: usize) -> bool {
    // SAFETY: forwards valid pointer/length to scalar fallback.
    unsafe { like_has_high_scalar(p, len) }
}

/// # Safety
/// Caller must ensure AVX2 is supported on the CPU; `src` and `dst` valid for `len` bytes (may alias).
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[inline(never)]
#[target_feature(enable = "avx2")]
pub unsafe extern "C" fn sift_like_fold_ascii_avx2(
    src: *const u8,
    dst: *mut u8,
    len: usize,
) -> bool {
    use core::arch::x86_64::{
        __m256i, _mm256_and_si256, _mm256_cmpgt_epi8, _mm256_loadu_si256, _mm256_movemask_epi8,
        _mm256_or_si256, _mm256_set1_epi8, _mm256_setzero_si256, _mm256_storeu_si256,
        _mm256_sub_epi8,
    };

    if len == 0 || src.is_null() || dst.is_null() {
        return false;
    }
    let mut i = 0usize;
    // SAFETY: AVX2 enabled; raw pointers allow `src == dst` in-place folding within `0..len`.
    unsafe {
        let sub_a = _mm256_set1_epi8((b'A' as i16 - 128) as i8);
        let bound = _mm256_set1_epi8((-128 + 26) as i8);
        let bit20 = _mm256_set1_epi8(0x20);
        let mut any_hi = _mm256_setzero_si256();
        while i + 32 <= len {
            let v = _mm256_loadu_si256(src.add(i).cast::<__m256i>());
            let is_up = _mm256_cmpgt_epi8(bound, _mm256_sub_epi8(v, sub_a));
            let folded = _mm256_or_si256(v, _mm256_and_si256(is_up, bit20));
            any_hi = _mm256_or_si256(any_hi, v);
            _mm256_storeu_si256(dst.add(i).cast::<__m256i>(), folded);
            i += 32;
        }
        let mut hi = _mm256_movemask_epi8(any_hi) != 0;
        while i < len {
            let b = *src.add(i);
            hi |= (b & 0x80) != 0;
            *dst.add(i) = if b.is_ascii_uppercase() { b | 0x20 } else { b };
            i += 1;
        }
        hi
    }
}

/// # Safety
/// `src` and `dst` must hold `len` bytes (may alias).
#[cfg(not(all(not(feature = "simd-none"), target_arch = "x86_64")))]
pub unsafe extern "C" fn sift_like_fold_ascii_avx2(
    src: *const u8,
    dst: *mut u8,
    len: usize,
) -> bool {
    // SAFETY: forwards valid pointers to scalar fallback.
    unsafe { like_fold_ascii_scalar(src, dst, len) }
}

/// # Safety
/// `nd` must be valid; `hay` valid for `hlen` bytes.
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
#[inline(never)]
pub unsafe extern "C" fn sift_like_find_neon(
    nd: *const SiftLikeNeedle,
    hay: *const u8,
    hlen: usize,
) -> i64 {
    use core::arch::aarch64::{
        vandq_u8, vceqq_u8, vdupq_n_u8, vget_lane_u64, vld1q_u8, vorrq_u8, vreinterpret_u64_u8,
        vreinterpretq_u16_u8, vshrn_n_u16,
    };

    // SAFETY: caller guarantees valid `nd` and `hay[..hlen]`.
    let n = match unsafe { like_find_preflight(nd, hay, hlen) } {
        FindPreflight::Done(r) => return r,
        FindPreflight::Search(n) => n,
    };
    let m = n.len as usize;
    let (mut i, mut spent) = (0usize, 0usize);
    // SAFETY: AArch64 NEON baseline; loop guarantees both 16-byte loads stay in `hay[..hlen]`.
    unsafe {
        let vf = vdupq_n_u8(n.first);
        let vl = vdupq_n_u8(n.last);
        let of = vdupq_n_u8(n.first_or);
        let ol = vdupq_n_u8(n.last_or);
        while i + m - 1 + 16 <= hlen {
            let a = vld1q_u8(hay.add(i));
            let b = vld1q_u8(hay.add(i + m - 1));
            let eq = vandq_u8(vceqq_u8(vorrq_u8(a, of), vf), vceqq_u8(vorrq_u8(b, ol), vl));
            let mut mask = vget_lane_u64(
                vreinterpret_u64_u8(vshrn_n_u16(vreinterpretq_u16_u8(eq), 4)),
                0,
            );
            while mask != 0 {
                let tz = mask.trailing_zeros();
                if let Some(res) =
                    verify_or_fallback(nd, hay, hlen, i, i + (tz as usize >> 2), m, &mut spent)
                {
                    return res;
                }
                mask &= !(0xFu64 << (tz & !3));
            }
            i += 16;
        }
        let r = sift_like_find_scalar(nd, hay.add(i), hlen - i);
        if r < 0 { -1 } else { i as i64 + r }
    }
}

/// # Safety
/// `nd` must be valid; `hay` valid for `hlen` bytes.
#[cfg(not(all(not(feature = "simd-none"), target_arch = "aarch64")))]
pub unsafe extern "C" fn sift_like_find_neon(
    nd: *const SiftLikeNeedle,
    hay: *const u8,
    hlen: usize,
) -> i64 {
    // SAFETY: forwards valid pointers to scalar fallback.
    unsafe { sift_like_find_scalar(nd, hay, hlen) }
}

/// # Safety
/// `p` must hold `len` readable bytes.
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
#[inline(never)]
pub unsafe extern "C" fn sift_like_has_high_neon(p: *const u8, len: usize) -> bool {
    use core::arch::aarch64::{vld1q_u8, vmaxvq_u8};

    if len == 0 || p.is_null() {
        return false;
    }
    let mut i = 0usize;
    // SAFETY: AArch64 NEON baseline; `i + 16 <= len` keeps loads in bounds.
    unsafe {
        while i + 16 <= len {
            if (vmaxvq_u8(vld1q_u8(p.add(i))) & 0x80) != 0 {
                return true;
            }
            i += 16;
        }
        while i < len {
            if (*p.add(i) & 0x80) != 0 {
                return true;
            }
            i += 1;
        }
    }
    false
}

/// # Safety
/// `p` must hold `len` readable bytes.
#[cfg(not(all(not(feature = "simd-none"), target_arch = "aarch64")))]
pub unsafe extern "C" fn sift_like_has_high_neon(p: *const u8, len: usize) -> bool {
    // SAFETY: forwards valid pointer/length to scalar fallback.
    unsafe { neon_high_fallback(p, len) }
}

/// # Safety
/// `src` and `dst` must hold `len` bytes (may alias).
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
#[inline(never)]
pub unsafe extern "C" fn sift_like_fold_ascii_neon(
    src: *const u8,
    dst: *mut u8,
    len: usize,
) -> bool {
    use core::arch::aarch64::{
        vandq_u8, vcgeq_u8, vcleq_u8, vdupq_n_u8, vld1q_u8, vmaxvq_u8, vorrq_u8, vst1q_u8,
    };

    if len == 0 || src.is_null() || dst.is_null() {
        return false;
    }
    let mut i = 0usize;
    // SAFETY: AArch64 NEON baseline; raw pointers allow `src == dst` in-place folding.
    unsafe {
        let va = vdupq_n_u8(b'A');
        let vz = vdupq_n_u8(b'Z');
        let b20 = vdupq_n_u8(0x20);
        let mut any_hi = vdupq_n_u8(0);
        while i + 16 <= len {
            let v = vld1q_u8(src.add(i));
            let is_up = vandq_u8(vcgeq_u8(v, va), vcleq_u8(v, vz));
            let folded = vorrq_u8(v, vandq_u8(is_up, b20));
            any_hi = vorrq_u8(any_hi, v);
            vst1q_u8(dst.add(i), folded);
            i += 16;
        }
        let mut hi = (vmaxvq_u8(any_hi) & 0x80) != 0;
        while i < len {
            let b = *src.add(i);
            hi |= (b & 0x80) != 0;
            *dst.add(i) = if b.is_ascii_uppercase() { b | 0x20 } else { b };
            i += 1;
        }
        hi
    }
}

/// # Safety
/// `src` and `dst` must hold `len` bytes (may alias).
#[cfg(not(all(not(feature = "simd-none"), target_arch = "aarch64")))]
pub unsafe extern "C" fn sift_like_fold_ascii_neon(
    src: *const u8,
    dst: *mut u8,
    len: usize,
) -> bool {
    // SAFETY: forwards valid pointers to scalar fallback.
    unsafe { neon_fold_fallback(src, dst, len) }
}
