//! C-ABI FFI exports for shredder SIMD kernel tables (`sift_shred_kernels_avx2`,
//! `sift_shred_kernels_avx512`, `sift_shred_kernels_neon`), replacing
//! `src/col/shred/{avx2,avx512,neon}.c` and `src/col/shred/vec.h`.

use core::slice;

#[allow(unused_imports)]
use crate::abi::consts::SIFT_SHRED_OVERFLOW;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_SHRED_VALUE;

/// C-ABI mirror of `SiftShredKernels` in `src/col/shred/shred.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftShredKernels {
    pub state_counts: unsafe extern "C" fn(state: *const u8, n: u32, counts: *mut u32),
    pub state_bits: unsafe extern "C" fn(state: *const u8, n: u32, nulls: *mut u64, ovf: *mut u64),
    pub minmax_i64: unsafe extern "C" fn(
        state: *const u8,
        val: *const i64,
        n: u32,
        min: *mut i64,
        max: *mut i64,
    ) -> bool,
    pub minmax_f64: unsafe extern "C" fn(
        state: *const u8,
        val: *const f64,
        n: u32,
        min: *mut f64,
        max: *mut f64,
    ) -> bool,
}

#[allow(dead_code)]
unsafe extern "C" fn state_counts_sc(state: *const u8, n: u32, counts: *mut u32) {
    let mut c = [0u32; 4];
    if n > 0 {
        // SAFETY: caller guarantees `state` holds `n` bytes in `0..=3`.
        let s = unsafe { slice::from_raw_parts(state, n as usize) };
        for &b in s {
            c[usize::from(b & 3)] += 1;
        }
    }
    // SAFETY: caller guarantees `counts` holds 4 writable u32s.
    unsafe { slice::from_raw_parts_mut(counts, 4).copy_from_slice(&c) };
}

#[allow(dead_code)]
pub(crate) unsafe extern "C" fn state_bits_sc(
    state: *const u8,
    n: u32,
    nulls: *mut u64,
    ovf: *mut u64,
) {
    let nw = (n as usize).div_ceil(64);
    if nw == 0 {
        return;
    }
    // SAFETY: caller guarantees `nulls` and `ovf` hold `ceil(n / 64)` u64s and `state` holds `n` bytes.
    unsafe {
        let ns = slice::from_raw_parts_mut(nulls, nw);
        let os = slice::from_raw_parts_mut(ovf, nw);
        ns.fill(0);
        os.fill(0);
        let st = slice::from_raw_parts(state, n as usize);
        for (i, &b) in st.iter().enumerate() {
            ns[i >> 6] |= u64::from(b != SIFT_SHRED_VALUE) << (i & 63);
            os[i >> 6] |= u64::from(b == SIFT_SHRED_OVERFLOW) << (i & 63);
        }
    }
}

#[allow(dead_code)]
#[inline(always)]
pub(crate) unsafe fn minmax_sc<T: Copy + PartialOrd>(
    state: *const u8,
    val: *const T,
    n: u32,
    init: T,
    min: *mut T,
    max: *mut T,
) -> bool {
    let mut found = false;
    let mut lo = init;
    let mut hi = init;
    if n > 0 {
        // SAFETY: caller guarantees `state` and `val` hold `n` elements.
        unsafe {
            let st = slice::from_raw_parts(state, n as usize);
            let vs = slice::from_raw_parts(val, n as usize);
            for i in 0..(n as usize) {
                if st[i] != SIFT_SHRED_VALUE {
                    continue;
                }
                let v = vs[i];
                if !found || v < lo {
                    lo = v;
                }
                if !found || v > hi {
                    hi = v;
                }
                found = true;
            }
        }
    }
    if found {
        // SAFETY: caller guarantees `min` and `max` are writable.
        unsafe {
            *min = lo;
            *max = hi;
        }
    }
    found
}

#[allow(dead_code)]
unsafe extern "C" fn minmax_i64_sc(
    state: *const u8,
    val: *const i64,
    n: u32,
    min: *mut i64,
    max: *mut i64,
) -> bool {
    // SAFETY: forwards validated arguments to generic scalar helper.
    unsafe { minmax_sc(state, val, n, 0i64, min, max) }
}

#[allow(dead_code)]
unsafe extern "C" fn minmax_f64_sc(
    state: *const u8,
    val: *const f64,
    n: u32,
    min: *mut f64,
    max: *mut f64,
) -> bool {
    // SAFETY: forwards validated arguments to generic scalar helper.
    unsafe { minmax_sc(state, val, n, 0.0f64, min, max) }
}

#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod x86 {
    use core::arch::x86_64::*;
    use core::ptr;
    use core::slice;

    use super::{SIFT_SHRED_OVERFLOW, SIFT_SHRED_VALUE, SiftShredKernels};

    #[inline(always)]
    const fn lowbits(rem: u32) -> u64 {
        if rem >= 64 {
            u64::MAX
        } else {
            (1u64 << rem) - 1
        }
    }

    #[inline(never)]
    #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
    unsafe extern "C" fn state_counts_avx2(state: *const u8, n: u32, counts: *mut u32) {
        // SAFETY: AVX2+POPCNT enabled; caller guarantees `state[..n]` and `counts[..4]`.
        unsafe {
            let z = _mm256_setzero_si256();
            let s1 = _mm256_set1_epi8(1);
            let s2 = _mm256_set1_epi8(2);
            let s3 = _mm256_set1_epi8(3);
            let (mut c0, mut c1, mut c2, mut c3) = (0u32, 0u32, 0u32, 0u32);
            let mut i = 0u32;
            while i + 32 <= n {
                let v = _mm256_loadu_si256(state.add(i as usize).cast());
                c0 += _popcnt32(_mm256_movemask_epi8(_mm256_cmpeq_epi8(v, z))) as u32;
                c1 += _popcnt32(_mm256_movemask_epi8(_mm256_cmpeq_epi8(v, s1))) as u32;
                c2 += _popcnt32(_mm256_movemask_epi8(_mm256_cmpeq_epi8(v, s2))) as u32;
                c3 += _popcnt32(_mm256_movemask_epi8(_mm256_cmpeq_epi8(v, s3))) as u32;
                i += 32;
            }
            while i < n {
                let b = *state.add(i as usize);
                c0 += u32::from(b == 0);
                c1 += u32::from(b == 1);
                c2 += u32::from(b == 2);
                c3 += u32::from(b == 3);
                i += 1;
            }
            slice::from_raw_parts_mut(counts, 4).copy_from_slice(&[c0, c1, c2, c3]);
        }
    }

    #[inline(never)]
    #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
    unsafe extern "C" fn state_bits_avx2(state: *const u8, n: u32, nulls: *mut u64, ovf: *mut u64) {
        // SAFETY: AVX2 enabled; caller guarantees valid buffers.
        unsafe {
            let s2 = _mm256_set1_epi8(SIFT_SHRED_VALUE as i8);
            let s3 = _mm256_set1_epi8(SIFT_SHRED_OVERFLOW as i8);
            let mut i = 0u32;
            while i + 64 <= n {
                let a = _mm256_loadu_si256(state.add(i as usize).cast());
                let b = _mm256_loadu_si256(state.add(i as usize + 32).cast());
                let val = u64::from(_mm256_movemask_epi8(_mm256_cmpeq_epi8(a, s2)) as u32)
                    | (u64::from(_mm256_movemask_epi8(_mm256_cmpeq_epi8(b, s2)) as u32) << 32);
                let ov = u64::from(_mm256_movemask_epi8(_mm256_cmpeq_epi8(a, s3)) as u32)
                    | (u64::from(_mm256_movemask_epi8(_mm256_cmpeq_epi8(b, s3)) as u32) << 32);
                *nulls.add((i / 64) as usize) = !val;
                *ovf.add((i / 64) as usize) = ov;
                i += 64;
            }
            if i < n {
                let (mut nw, mut ow) = (0u64, 0u64);
                for j in 0..(n - i) {
                    let b = *state.add((i + j) as usize);
                    nw |= u64::from(b != SIFT_SHRED_VALUE) << j;
                    ow |= u64::from(b == SIFT_SHRED_OVERFLOW) << j;
                }
                *nulls.add((i / 64) as usize) = nw;
                *ovf.add((i / 64) as usize) = ow;
            }
        }
    }

    #[inline(always)]
    unsafe fn value_lanes_avx2(p: *const u8) -> __m256i {
        // SAFETY: called inside AVX2 target feature; `p` has 4 readable bytes.
        unsafe {
            let w = ptr::read_unaligned(p.cast::<i32>());
            let b = _mm_cvtsi32_si128(w);
            _mm256_cmpeq_epi64(
                _mm256_cvtepu8_epi64(b),
                _mm256_set1_epi64x(i64::from(SIFT_SHRED_VALUE)),
            )
        }
    }

    #[inline(never)]
    #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
    unsafe extern "C" fn minmax_i64_avx2(
        state: *const u8,
        val: *const i64,
        n: u32,
        min: *mut i64,
        max: *mut i64,
    ) -> bool {
        // SAFETY: AVX2 enabled; caller guarantees `state[..n]` and `val[..n]`.
        unsafe {
            let imax = _mm256_set1_epi64x(i64::MAX);
            let imin = _mm256_set1_epi64x(i64::MIN);
            let mut mn = imax;
            let mut mx = imin;
            let mut any = _mm256_setzero_si256();
            let mut i = 0u32;
            while i + 4 <= n {
                let m = value_lanes_avx2(state.add(i as usize));
                let v = _mm256_loadu_si256(val.add(i as usize).cast());
                let a = _mm256_blendv_epi8(imax, v, m);
                let b = _mm256_blendv_epi8(imin, v, m);
                mn = _mm256_blendv_epi8(mn, a, _mm256_cmpgt_epi64(mn, a));
                mx = _mm256_blendv_epi8(mx, b, _mm256_cmpgt_epi64(b, mx));
                any = _mm256_or_si256(any, m);
                i += 4;
            }
            let mut found = _mm256_testz_si256(any, any) == 0;
            let (mut tmn, mut tmx) = ([0i64; 4], [0i64; 4]);
            _mm256_storeu_si256(tmn.as_mut_ptr().cast(), mn);
            _mm256_storeu_si256(tmx.as_mut_ptr().cast(), mx);
            let mut lo = i64::MAX;
            let mut hi = i64::MIN;
            for k in 0..4 {
                lo = lo.min(tmn[k]);
                hi = hi.max(tmx[k]);
            }
            while i < n {
                if *state.add(i as usize) == SIFT_SHRED_VALUE {
                    let v = *val.add(i as usize);
                    lo = lo.min(v);
                    hi = hi.max(v);
                    found = true;
                }
                i += 1;
            }
            if found {
                *min = lo;
                *max = hi;
            }
            found
        }
    }

    #[inline(never)]
    #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
    unsafe extern "C" fn minmax_f64_avx2(
        state: *const u8,
        val: *const f64,
        n: u32,
        min: *mut f64,
        max: *mut f64,
    ) -> bool {
        // SAFETY: AVX2 enabled; caller guarantees `state[..n]` and `val[..n]`.
        unsafe {
            let pinf = _mm256_set1_pd(f64::INFINITY);
            let ninf = _mm256_set1_pd(f64::NEG_INFINITY);
            let mut mn = pinf;
            let mut mx = ninf;
            let mut any = _mm256_setzero_si256();
            let mut i = 0u32;
            while i + 4 <= n {
                let m = value_lanes_avx2(state.add(i as usize));
                let md = _mm256_castsi256_pd(m);
                let v = _mm256_loadu_pd(val.add(i as usize));
                mn = _mm256_min_pd(mn, _mm256_blendv_pd(pinf, v, md));
                mx = _mm256_max_pd(mx, _mm256_blendv_pd(ninf, v, md));
                any = _mm256_or_si256(any, m);
                i += 4;
            }
            let mut found = _mm256_testz_si256(any, any) == 0;
            let (mut tmn, mut tmx) = ([0.0f64; 4], [0.0f64; 4]);
            _mm256_storeu_pd(tmn.as_mut_ptr(), mn);
            _mm256_storeu_pd(tmx.as_mut_ptr(), mx);
            let mut lo = f64::INFINITY;
            let mut hi = f64::NEG_INFINITY;
            for k in 0..4 {
                if tmn[k] < lo {
                    lo = tmn[k];
                }
                if tmx[k] > hi {
                    hi = tmx[k];
                }
            }
            while i < n {
                if *state.add(i as usize) == SIFT_SHRED_VALUE {
                    let v = *val.add(i as usize);
                    if v < lo {
                        lo = v;
                    }
                    if v > hi {
                        hi = v;
                    }
                    found = true;
                }
                i += 1;
            }
            if found {
                *min = lo;
                *max = hi;
            }
            found
        }
    }

    #[inline(never)]
    #[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
    unsafe extern "C" fn state_counts_avx512(state: *const u8, n: u32, counts: *mut u32) {
        // SAFETY: AVX-512 enabled.
        unsafe {
            let mut c = [0u32; 4];
            let mut i = 0u32;
            while i < n {
                let valid = lowbits(n - i);
                let v = _mm512_maskz_loadu_epi8(valid, state.add(i as usize).cast());
                c[0] +=
                    _popcnt64(_mm512_mask_cmpeq_epi8_mask(valid, v, _mm512_setzero_si512()) as i64)
                        as u32;
                c[1] += _popcnt64(_mm512_mask_cmpeq_epi8_mask(valid, v, _mm512_set1_epi8(1)) as i64)
                    as u32;
                c[2] += _popcnt64(_mm512_mask_cmpeq_epi8_mask(valid, v, _mm512_set1_epi8(2)) as i64)
                    as u32;
                c[3] += _popcnt64(_mm512_mask_cmpeq_epi8_mask(valid, v, _mm512_set1_epi8(3)) as i64)
                    as u32;
                i += 64;
            }
            slice::from_raw_parts_mut(counts, 4).copy_from_slice(&c);
        }
    }

    #[inline(never)]
    #[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
    unsafe extern "C" fn state_bits_avx512(
        state: *const u8,
        n: u32,
        nulls: *mut u64,
        ovf: *mut u64,
    ) {
        // SAFETY: AVX-512 enabled.
        unsafe {
            let s2 = _mm512_set1_epi8(SIFT_SHRED_VALUE as i8);
            let s3 = _mm512_set1_epi8(SIFT_SHRED_OVERFLOW as i8);
            let mut i = 0u32;
            while i < n {
                let valid = lowbits(n - i);
                let v = _mm512_maskz_loadu_epi8(valid, state.add(i as usize).cast());
                *nulls.add((i / 64) as usize) = valid & !_mm512_cmpeq_epi8_mask(v, s2);
                *ovf.add((i / 64) as usize) = _mm512_mask_cmpeq_epi8_mask(valid, v, s3);
                i += 64;
            }
        }
    }

    #[inline(always)]
    unsafe fn value_mask8_avx512(state: *const u8, i: u32, n: u32, sv: __m128i) -> __mmask8 {
        // SAFETY: called inside AVX-512 target feature; `valid` masks tail bytes.
        unsafe {
            let valid = lowbits((n - i).min(8)) as u16;
            let s = _mm_maskz_loadu_epi8(valid, state.add(i as usize).cast());
            _mm_mask_cmpeq_epi8_mask(valid, s, sv) as __mmask8
        }
    }

    #[inline(never)]
    #[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
    unsafe extern "C" fn minmax_i64_avx512(
        state: *const u8,
        val: *const i64,
        n: u32,
        min: *mut i64,
        max: *mut i64,
    ) -> bool {
        // SAFETY: AVX-512 enabled.
        unsafe {
            let mut mn = _mm512_set1_epi64(i64::MAX);
            let mut mx = _mm512_set1_epi64(i64::MIN);
            let mut any: __mmask8 = 0;
            let sv = _mm_set1_epi8(SIFT_SHRED_VALUE as i8);
            for i in (0..n).step_by(8) {
                let k = value_mask8_avx512(state, i, n, sv);
                let v = _mm512_maskz_loadu_epi64(k, val.add(i as usize).cast());
                mn = _mm512_mask_min_epi64(mn, k, mn, v);
                mx = _mm512_mask_max_epi64(mx, k, mx, v);
                any |= k;
            }
            if any != 0 {
                *min = _mm512_reduce_min_epi64(mn);
                *max = _mm512_reduce_max_epi64(mx);
            }
            any != 0
        }
    }

    #[inline(never)]
    #[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
    unsafe extern "C" fn minmax_f64_avx512(
        state: *const u8,
        val: *const f64,
        n: u32,
        min: *mut f64,
        max: *mut f64,
    ) -> bool {
        // SAFETY: AVX-512 enabled.
        unsafe {
            let mut mn = _mm512_set1_pd(f64::INFINITY);
            let mut mx = _mm512_set1_pd(f64::NEG_INFINITY);
            let mut any: __mmask8 = 0;
            let sv = _mm_set1_epi8(SIFT_SHRED_VALUE as i8);
            for i in (0..n).step_by(8) {
                let k = value_mask8_avx512(state, i, n, sv);
                let v = _mm512_maskz_loadu_pd(k, val.add(i as usize));
                mn = _mm512_mask_min_pd(mn, k, mn, v);
                mx = _mm512_mask_max_pd(mx, k, mx, v);
                any |= k;
            }
            if any != 0 {
                *min = _mm512_reduce_min_pd(mn);
                *max = _mm512_reduce_max_pd(mx);
            }
            any != 0
        }
    }

    pub(crate) const SHRED_TABLE_AVX2: SiftShredKernels = SiftShredKernels {
        state_counts: state_counts_avx2,
        state_bits: state_bits_avx2,
        minmax_i64: minmax_i64_avx2,
        minmax_f64: minmax_f64_avx2,
    };

    pub(crate) const SHRED_TABLE_AVX512: SiftShredKernels = SiftShredKernels {
        state_counts: state_counts_avx512,
        state_bits: state_bits_avx512,
        minmax_i64: minmax_i64_avx512,
        minmax_f64: minmax_f64_avx512,
    };
}

#[allow(dead_code)]
const SHRED_SCALAR_TABLE: SiftShredKernels = SiftShredKernels {
    state_counts: state_counts_sc,
    state_bits: state_bits_sc,
    minmax_i64: minmax_i64_sc,
    minmax_f64: minmax_f64_sc,
};

#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub static sift_shred_kernels_avx2: SiftShredKernels = x86::SHRED_TABLE_AVX2;

#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub static sift_shred_kernels_avx512: SiftShredKernels = x86::SHRED_TABLE_AVX512;

#[cfg(not(all(not(feature = "simd-none"), target_arch = "x86_64")))]
#[unsafe(no_mangle)]
pub static sift_shred_kernels_avx2: SiftShredKernels = SHRED_SCALAR_TABLE;

#[cfg(not(all(not(feature = "simd-none"), target_arch = "x86_64")))]
#[unsafe(no_mangle)]
pub static sift_shred_kernels_avx512: SiftShredKernels = SHRED_SCALAR_TABLE;

#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
mod neon {
    use core::arch::aarch64::*;
    use core::slice;

    use super::{SiftShredKernels, minmax_f64_sc, minmax_i64_sc, state_bits_sc};

    #[inline(never)]
    unsafe extern "C" fn state_counts_neon(state: *const u8, n: u32, counts: *mut u32) {
        let mut c = [0u32; 4];
        let mut i = 0u32;
        // SAFETY: NEON baseline on AArch64.
        unsafe {
            while i + 16 <= n {
                let (mut a0, mut a1, mut a2, mut a3) =
                    (vdupq_n_u8(0), vdupq_n_u8(0), vdupq_n_u8(0), vdupq_n_u8(0));
                let end = (i + 255 * 16).min(n & !15u32);
                while i < end {
                    let v = vld1q_u8(state.add(i as usize));
                    a0 = vsubq_u8(a0, vceqq_u8(v, vdupq_n_u8(0)));
                    a1 = vsubq_u8(a1, vceqq_u8(v, vdupq_n_u8(1)));
                    a2 = vsubq_u8(a2, vceqq_u8(v, vdupq_n_u8(2)));
                    a3 = vsubq_u8(a3, vceqq_u8(v, vdupq_n_u8(3)));
                    i += 16;
                }
                c[0] += u32::from(vaddlvq_u8(a0));
                c[1] += u32::from(vaddlvq_u8(a1));
                c[2] += u32::from(vaddlvq_u8(a2));
                c[3] += u32::from(vaddlvq_u8(a3));
            }
            while i < n {
                c[usize::from(*state.add(i as usize) & 3)] += 1;
                i += 1;
            }
            slice::from_raw_parts_mut(counts, 4).copy_from_slice(&c);
        }
    }

    #[inline(never)]
    unsafe extern "C" fn state_bits_neon(state: *const u8, n: u32, nulls: *mut u64, ovf: *mut u64) {
        // SAFETY: forwards validated arguments.
        unsafe { state_bits_sc(state, n, nulls, ovf) };
    }

    #[inline(never)]
    unsafe extern "C" fn minmax_i64_neon(
        state: *const u8,
        val: *const i64,
        n: u32,
        min: *mut i64,
        max: *mut i64,
    ) -> bool {
        // SAFETY: forwards validated arguments.
        unsafe { minmax_i64_sc(state, val, n, min, max) }
    }

    #[inline(never)]
    unsafe extern "C" fn minmax_f64_neon(
        state: *const u8,
        val: *const f64,
        n: u32,
        min: *mut f64,
        max: *mut f64,
    ) -> bool {
        // SAFETY: forwards validated arguments.
        unsafe { minmax_f64_sc(state, val, n, min, max) }
    }

    pub(crate) const SHRED_TABLE_NEON: SiftShredKernels = SiftShredKernels {
        state_counts: state_counts_neon,
        state_bits: state_bits_neon,
        minmax_i64: minmax_i64_neon,
        minmax_f64: minmax_f64_neon,
    };
}

#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
#[unsafe(no_mangle)]
pub static sift_shred_kernels_neon: SiftShredKernels = neon::SHRED_TABLE_NEON;

#[cfg(not(all(not(feature = "simd-none"), target_arch = "aarch64")))]
#[unsafe(no_mangle)]
pub static sift_shred_kernels_neon: SiftShredKernels = SHRED_SCALAR_TABLE;
