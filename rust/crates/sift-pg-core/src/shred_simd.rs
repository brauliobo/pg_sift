#![cfg(all(not(feature = "simd-none"), any(target_arch = "x86_64", target_arch = "aarch64")))]
use crate::shred::{
    CSiftLikeNeedle, FindPreflight, fold_ascii_chunked, has_high_chunked, like_find_preflight, like_find_scalar_slice,
    like_verify_or_fallback,
};

macro_rules! like_io {
    ($(load $f:literal $n:ident([$t:ty; $k:literal]) -> $v:ty = $i:ident;)* $(store $sf:literal $sn:ident([$st:ty; $sk:literal], $sv:ty) = $si:ident;)*) => {
        $(#[inline] #[target_feature(enable = $f)] fn $n(s: &[$t; $k]) -> $v { unsafe { $i(s.as_ptr().cast()) } })*
        $(#[inline] #[target_feature(enable = $sf)] fn $sn(d: &mut [$st; $sk], v: $sv) { unsafe { $si(d.as_mut_ptr().cast(), v) } })*
    };
}

#[inline(always)]
fn find_chunked<const N: usize>(
    hay: &[u8],
    m: usize,
    mut step: impl FnMut(usize, &[u8; N], &[u8; N]) -> Option<i64>,
    tail: impl FnOnce(&[u8]) -> i64,
) -> i64 {
    let mut i = 0usize;
    if let Some(lim) = hay.len().checked_sub(m - 1) {
        let ((a_b, _), (b_b, _)) = (hay[..lim].as_chunks::<N>(), hay[m - 1..].as_chunks::<N>());
        for (a, b) in a_b.iter().zip(b_b) {
            if let Some(res) = step(i, a, b) {
                return res;
            }
            i += N;
        }
    }
    let r = tail(&hay[i..]);
    if r < 0 { -1 } else { i as i64 + r }
}

#[cfg(target_arch = "x86_64")]
mod x86 {
    use super::*;
    use crate::shred::like_verify_slice;
    use core::arch::x86_64::{
        __m128i, __m256i, _mm_and_si128, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_or_si128,
        _mm_set1_epi8, _mm256_and_si256, _mm256_cmpeq_epi8, _mm256_cmpgt_epi8, _mm256_loadu_si256,
        _mm256_movemask_epi8, _mm256_or_si256, _mm256_set1_epi8, _mm256_setzero_si256, _mm256_storeu_si256,
        _mm256_sub_epi8,
    };

    like_io! {
        load "sse2" load128([u8; 16]) -> __m128i = _mm_loadu_si128;
        load "avx" load256([u8; 32]) -> __m256i = _mm256_loadu_si256;
        store "avx" store256([u8; 32], __m256i) = _mm256_storeu_si256;
    }

    #[inline(never)]
    #[target_feature(enable = "avx2")]
    fn find_sse2_slice(n: &CSiftLikeNeedle, needle: &[u8], hay: &[u8]) -> i64 {
        let m = needle.len();
        let (Some(a_b), Some(b_b)) = (hay.first_chunk::<16>(), hay.get(m - 1..).and_then(|s| s.first_chunk::<16>()))
        else {
            return like_find_scalar_slice(n, needle, hay);
        };
        let (vf, vl) = (_mm_set1_epi8(n.first as i8), _mm_set1_epi8(n.last as i8));
        let (of, ol) = (_mm_set1_epi8(n.first_or as i8), _mm_set1_epi8(n.last_or as i8));
        let mut mask = _mm_movemask_epi8(_mm_and_si128(
            _mm_cmpeq_epi8(_mm_or_si128(load128(a_b), of), vf),
            _mm_cmpeq_epi8(_mm_or_si128(load128(b_b), ol), vl),
        )) as u32;
        while mask != 0 {
            let p = mask.trailing_zeros() as usize;
            if like_verify_slice(needle, n.fold, &hay[p..]) {
                return p as i64;
            }
            mask &= mask - 1;
        }
        let r = like_find_scalar_slice(n, needle, &hay[16..]);
        if r < 0 { -1 } else { 16 + r }
    }

    #[inline(never)]
    #[target_feature(enable = "avx2")]
    pub unsafe extern "C" fn sift_like_find_avx2(nd: *const CSiftLikeNeedle, hay: *const u8, hlen: usize) -> i64 {
        let (n, needle, hay_s) =
            match unsafe { like_find_preflight(nd.as_ref(), sift_pg_base::guard::opt_slice(hay, hlen)) } {
                FindPreflight::Done(r) => return r,
                FindPreflight::Search(n, needle, hay_s) => (n, needle, hay_s),
            };
        let (vf, vl) = (_mm256_set1_epi8(n.first as i8), _mm256_set1_epi8(n.last as i8));
        let (of, ol) = (_mm256_set1_epi8(n.first_or as i8), _mm256_set1_epi8(n.last_or as i8));
        let mut spent = 0usize;
        find_chunked::<32>(
            hay_s,
            needle.len(),
            |i, a, b| {
                let mut mask = _mm256_movemask_epi8(_mm256_and_si256(
                    _mm256_cmpeq_epi8(_mm256_or_si256(load256(a), of), vf),
                    _mm256_cmpeq_epi8(_mm256_or_si256(load256(b), ol), vl),
                )) as u32;
                while mask != 0 {
                    let p = mask.trailing_zeros() as usize;
                    if let Some(res) = like_verify_or_fallback(needle, n.fold, hay_s, i, i + p, &mut spent) {
                        return Some(res);
                    }
                    mask &= mask - 1;
                }
                None
            },
            |tail| find_sse2_slice(&n, needle, tail),
        )
    }

    #[inline(never)]
    #[target_feature(enable = "avx2")]
    pub unsafe extern "C" fn sift_like_has_high_avx2(p: *const u8, len: usize) -> bool {
        unsafe {
            has_high_chunked::<32>(sift_pg_base::guard::opt_slice(p, len), |b| _mm256_movemask_epi8(load256(b)) != 0)
        }
    }

    #[inline(never)]
    #[target_feature(enable = "avx2")]
    pub unsafe extern "C" fn sift_like_fold_ascii_avx2(src: *const u8, dst: *mut u8, len: usize) -> bool {
        let (sub_a, bound, bit20) =
            (_mm256_set1_epi8((b'A' as i16 - 128) as i8), _mm256_set1_epi8((-128 + 26) as i8), _mm256_set1_epi8(0x20));
        unsafe {
            fold_ascii_chunked::<32, _>(
                src,
                dst,
                len,
                _mm256_setzero_si256(),
                |any_hi, s, d| {
                    let v = load256(s);
                    let is_up = _mm256_cmpgt_epi8(bound, _mm256_sub_epi8(v, sub_a));
                    *any_hi = _mm256_or_si256(*any_hi, v);
                    store256(d, _mm256_or_si256(v, _mm256_and_si256(is_up, bit20)));
                },
                |any_hi| _mm256_movemask_epi8(any_hi) != 0,
            )
        }
    }
}
#[cfg(target_arch = "x86_64")]
pub use x86::{sift_like_find_avx2, sift_like_fold_ascii_avx2, sift_like_has_high_avx2};

#[cfg(target_arch = "aarch64")]
mod neon {
    use super::*;
    use core::arch::aarch64::{
        uint8x16_t, vandq_u8, vceqq_u8, vcgeq_u8, vcleq_u8, vdupq_n_u8, vget_lane_u64, vld1q_u8, vmaxvq_u8, vorrq_u8,
        vreinterpret_u64_u8, vreinterpretq_u16_u8, vshrn_n_u16, vst1q_u8,
    };

    like_io! {
        load "neon" load_u8([u8; 16]) -> uint8x16_t = vld1q_u8;
        store "neon" store_u8([u8; 16], uint8x16_t) = vst1q_u8;
    }

    #[inline(never)]
    #[target_feature(enable = "neon")]
    pub unsafe extern "C" fn sift_like_find_neon(nd: *const CSiftLikeNeedle, hay: *const u8, hlen: usize) -> i64 {
        let (n, needle, hay_s) =
            match unsafe { like_find_preflight(nd.as_ref(), sift_pg_base::guard::opt_slice(hay, hlen)) } {
                FindPreflight::Done(r) => return r,
                FindPreflight::Search(n, needle, hay_s) => (n, needle, hay_s),
            };
        let (vf, vl) = (vdupq_n_u8(n.first), vdupq_n_u8(n.last));
        let (of, ol) = (vdupq_n_u8(n.first_or), vdupq_n_u8(n.last_or));
        let mut spent = 0usize;
        find_chunked::<16>(
            hay_s,
            needle.len(),
            |i, a, b| {
                let eq = vandq_u8(vceqq_u8(vorrq_u8(load_u8(a), of), vf), vceqq_u8(vorrq_u8(load_u8(b), ol), vl));
                let mut mask = vget_lane_u64::<0>(vreinterpret_u64_u8(vshrn_n_u16::<4>(vreinterpretq_u16_u8(eq))));
                while mask != 0 {
                    let tz = mask.trailing_zeros();
                    if let Some(res) =
                        like_verify_or_fallback(needle, n.fold, hay_s, i, i + (tz as usize >> 2), &mut spent)
                    {
                        return Some(res);
                    }
                    mask &= !(0xFu64 << (tz & !3));
                }
                None
            },
            |tail| like_find_scalar_slice(&n, needle, tail),
        )
    }

    #[inline(never)]
    #[target_feature(enable = "neon")]
    pub unsafe extern "C" fn sift_like_has_high_neon(p: *const u8, len: usize) -> bool {
        unsafe {
            has_high_chunked::<16>(sift_pg_base::guard::opt_slice(p, len), |b| (vmaxvq_u8(load_u8(b)) & 0x80) != 0)
        }
    }

    #[inline(never)]
    #[target_feature(enable = "neon")]
    pub unsafe extern "C" fn sift_like_fold_ascii_neon(src: *const u8, dst: *mut u8, len: usize) -> bool {
        let (va, vz, b20) = (vdupq_n_u8(b'A'), vdupq_n_u8(b'Z'), vdupq_n_u8(0x20));
        unsafe {
            fold_ascii_chunked::<16, _>(
                src,
                dst,
                len,
                vdupq_n_u8(0),
                |any_hi, s, d| {
                    let v = load_u8(s);
                    let is_up = vandq_u8(vcgeq_u8(v, va), vcleq_u8(v, vz));
                    *any_hi = vorrq_u8(*any_hi, v);
                    store_u8(d, vorrq_u8(v, vandq_u8(is_up, b20)));
                },
                |any_hi| (vmaxvq_u8(any_hi) & 0x80) != 0,
            )
        }
    }
}
#[cfg(target_arch = "aarch64")]
pub use neon::{sift_like_find_neon, sift_like_fold_ascii_neon, sift_like_has_high_neon};
