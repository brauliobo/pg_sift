//! x86-64 AVX-512 column chunk codec kernels replacing `src/col/codec/avx512.c`.

#![cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]

use core::arch::x86_64::*;
use core::ffi::c_void;
use core::slice;

use sift_simd::bits::{bytes_to_bits_avx512, count_nonzero_u8_avx512};
use sift_simd::codec::{
    alp_f8_from_keys_avx512, for_i64_u8_avx512, for_i64_u16_avx512, for_i64_u32_avx512,
    for_i64_u64_avx512, max32_avx512, pack32_avx512, range_u8_avx512, range_u16_avx512,
    range_u32_avx512, range_u64_avx512, unpack32_avx512,
};

use super::codec_kern::{
    SiftCcKernels, call_for_i64_u, call_pack32, call_range_u, call_unpack32, cc_alp_f4_sc,
    cc_alp_f8_sc, cc_alp_keys_f4_sc, cc_alp_keys_f8_sc, cc_for_sel_u8_sc, cc_for_sel_u16_sc,
    cc_for_sel_u32_sc, cc_scale32_sc, cc_scale64_sc, unpack_range32_rows,
};
use super::codec_kern_avx2::{
    cc_alprd_decode_f8_avx2, cc_bss_decode_f8_avx2, cc_bss_encode_f8_avx2, cc_delta_u32_avx2,
    cc_for_sel_u64_avx2, cc_i64_stats_delta_avx2, cc_prefix32_avx2, cc_prefix64_avx2,
    cc_sub_base_u32_avx2,
};

#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn cc_unpack32_avx512(
    src: *const u32,
    w: u32,
    rows: u32,
    base: u32,
    dst: *mut u32,
) {
    // SAFETY: AVX-512 enabled.
    unsafe {
        call_unpack32(src, w, rows, base, dst, |s, w, r, b, d| {
            unpack32_avx512(s, w, r, b, d)
        })
    };
}

#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn cc_pack32_avx512(src: *const u32, w: u32, rows: u32, dst: *mut u32) {
    // SAFETY: AVX-512 enabled.
    unsafe { call_pack32(src, w, rows, dst, |s, w, r, d| pack32_avx512(s, w, r, d)) };
}

#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn cc_unpack_range32_avx512(
    src: *const u32,
    w: u32,
    rows: u32,
    lo: u32,
    span: u32,
    bits: *mut u64,
) {
    // SAFETY: AVX-512 enabled.
    unsafe {
        let mask_v = _mm512_set1_epi32((if w >= 32 { u32::MAX } else { (1u32 << w) - 1 }) as i32);
        let add_v = _mm512_set1_epi32(0u32.wrapping_sub(lo) as i32);
        let span_v = _mm512_set1_epi32(span as i32);
        unpack_range32_rows(src, w, rows, lo, span, bits, |a, s, cross| {
            let sh_r = _mm_cvtsi32_si128(s as i32);
            let sh_l = _mm_cvtsi32_si128((32 - s) as i32);
            let mut x0 = _mm512_srl_epi32(_mm512_loadu_si512(a.cast()), sh_r);
            let mut x1 = _mm512_srl_epi32(_mm512_loadu_si512(a.add(16).cast()), sh_r);
            if cross {
                x0 = _mm512_or_si512(
                    x0,
                    _mm512_sll_epi32(_mm512_loadu_si512(a.add(32).cast()), sh_l),
                );
                x1 = _mm512_or_si512(
                    x1,
                    _mm512_sll_epi32(_mm512_loadu_si512(a.add(48).cast()), sh_l),
                );
            }
            let v0 = _mm512_add_epi32(_mm512_and_si512(x0, mask_v), add_v);
            let v1 = _mm512_add_epi32(_mm512_and_si512(x1, mask_v), add_v);
            u32::from(_mm512_cmple_epu32_mask(v0, span_v))
                | (u32::from(_mm512_cmple_epu32_mask(v1, span_v)) << 16)
        });
    }
}

#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn cc_max32_avx512(a: *const u32, n: u32) -> u32 {
    if n == 0 {
        return 0;
    }
    // SAFETY: AVX-512 enabled; `a` holds `n` u32s.
    unsafe { max32_avx512(slice::from_raw_parts(a, n as usize)) }
}

#[inline(always)]
unsafe fn alp_put_avx512(dst: *mut i64, d: __m512d, keys: bool) {
    // SAFETY: called inside AVX-512 target feature; `dst` has 8 i64s.
    unsafe {
        let mut b = _mm512_castpd_si512(d);
        if keys {
            b = _mm512_xor_si512(b, _mm512_srli_epi64::<1>(_mm512_srai_epi64::<63>(b)));
        }
        _mm512_storeu_si512(dst.cast(), b);
    }
}

#[inline(always)]
unsafe fn alp_run_f8_avx512(
    dst: *mut i64,
    u: *const u32,
    n: u32,
    dbase: i64,
    div: f64,
    keys: bool,
) -> u32 {
    let mut i = 0u32;
    // SAFETY: called inside AVX-512 target feature.
    unsafe {
        let sign = _mm256_set1_epi32(i32::MIN);
        let bias = _mm512_set1_pd(2_147_483_648.0 + (dbase as f64));
        let vdiv = _mm512_set1_pd(div);
        while i + 8 <= n {
            let x = _mm256_xor_si256(_mm256_loadu_si256(u.add(i as usize).cast()), sign);
            let d = _mm512_div_pd(_mm512_add_pd(_mm512_cvtepi32_pd(x), bias), vdiv);
            alp_put_avx512(dst.add(i as usize), d, keys);
            i += 8;
        }
    }
    i
}

#[inline(always)]
unsafe fn alp_run_f4_avx512(
    dst: *mut i64,
    u: *const u32,
    n: u32,
    dbase: i64,
    div: f32,
    keys: bool,
) -> u32 {
    let mut i = 0u32;
    // SAFETY: called inside AVX-512 target feature.
    unsafe {
        let vb = _mm512_set1_epi32(dbase as u32 as i32);
        let vdiv = _mm512_set1_ps(div);
        while i + 16 <= n {
            let x = _mm512_add_epi32(_mm512_loadu_si512(u.add(i as usize).cast()), vb);
            let q = _mm512_div_ps(_mm512_cvtepi32_ps(x), vdiv);
            alp_put_avx512(
                dst.add(i as usize),
                _mm512_cvtps_pd(_mm512_castps512_ps256(q)),
                keys,
            );
            alp_put_avx512(
                dst.add(i as usize + 8),
                _mm512_cvtps_pd(_mm512_extractf32x8_ps::<1>(q)),
                keys,
            );
            i += 16;
        }
    }
    i
}

#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn cc_alp_keys_f8_avx512(
    dst: *mut i64,
    u: *const u32,
    n: u32,
    dbase: i64,
    div: f64,
) {
    // SAFETY: AVX-512 enabled.
    unsafe {
        let i = alp_run_f8_avx512(dst, u, n, dbase, div, true);
        cc_alp_keys_f8_sc(dst.add(i as usize), u.add(i as usize), n - i, dbase, div);
    }
}

#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn cc_alp_keys_f4_avx512(
    dst: *mut i64,
    u: *const u32,
    n: u32,
    dbase: i64,
    div: f32,
) {
    // SAFETY: AVX-512 enabled.
    unsafe {
        let i = alp_run_f4_avx512(dst, u, n, dbase, div, true);
        cc_alp_keys_f4_sc(dst.add(i as usize), u.add(i as usize), n - i, dbase, div);
    }
}

#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn cc_alp_f8_avx512(dst: *mut f64, u: *const u32, n: u32, dbase: i64, div: f64) {
    // SAFETY: AVX-512 enabled.
    unsafe {
        let i = alp_run_f8_avx512(dst.cast(), u, n, dbase, div, false);
        cc_alp_f8_sc(dst.add(i as usize), u.add(i as usize), n - i, dbase, div);
    }
}

#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn cc_alp_f4_avx512(dst: *mut f64, u: *const u32, n: u32, dbase: i64, div: f32) {
    // SAFETY: AVX-512 enabled.
    unsafe {
        let i = alp_run_f4_avx512(dst.cast(), u, n, dbase, div, false);
        cc_alp_f4_sc(dst.add(i as usize), u.add(i as usize), n - i, dbase, div);
    }
}

#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn cc_rle_expand32_avx512(
    vals: *const u32,
    lens: *const u32,
    nruns: u32,
    mut dst: *mut u32,
) {
    // SAFETY: AVX-512 enabled; caller allocates `SIFT_COL_PAD` trailing bytes.
    unsafe {
        for r in 0..(nruns as usize) {
            let v = _mm512_set1_epi32(*vals.add(r) as i32);
            let len = *lens.add(r) as usize;
            for k in (0..len).step_by(16) {
                _mm512_storeu_si512(dst.add(k).cast(), v);
            }
            dst = dst.add(len);
        }
    }
}

#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn cc_scale32_avx512(a: *mut u32, n: u32, base: u32, mul: u32) {
    // SAFETY: AVX-512 enabled.
    unsafe {
        let vb = _mm512_set1_epi32(base as i32);
        let vm = _mm512_set1_epi32(mul as i32);
        for off in (0..(n as usize) & !15usize).step_by(16) {
            let p = a.add(off);
            let y = _mm512_add_epi32(vb, _mm512_mullo_epi32(_mm512_loadu_si512(p.cast()), vm));
            _mm512_storeu_si512(p.cast(), y);
        }
        let done = n & !15u32;
        cc_scale32_sc(a.add(done as usize), n - done, base, mul);
    }
}

#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn cc_scale64_avx512(a: *mut i64, n: u32, base: i64, mul: i64) {
    // SAFETY: AVX-512 DQ enabled.
    unsafe {
        let vb = _mm512_set1_epi64(base);
        let vm = _mm512_set1_epi64(mul);
        for off in (0..(n as usize) & !7usize).step_by(8) {
            let p = a.add(off);
            let y = _mm512_add_epi64(vb, _mm512_mullo_epi64(_mm512_loadu_si512(p.cast()), vm));
            _mm512_storeu_si512(p.cast(), y);
        }
        let done = n & !7u32;
        cc_scale64_sc(a.add(done as usize), n - done, base, mul);
    }
}

#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn cc_range_u8_avx512(
    a: *const c_void,
    n: u32,
    lo: u64,
    span: u64,
    bits: *mut u64,
) {
    // SAFETY: AVX-512 enabled.
    unsafe {
        call_range_u::<u8>(a, n, bits, |s, b| {
            range_u8_avx512(s, lo as u8, span as u8, b)
        })
    };
}

#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn cc_range_u16_avx512(
    a: *const c_void,
    n: u32,
    lo: u64,
    span: u64,
    bits: *mut u64,
) {
    // SAFETY: AVX-512 enabled.
    unsafe {
        call_range_u::<u16>(a, n, bits, |s, b| {
            range_u16_avx512(s, lo as u16, span as u16, b)
        })
    };
}

#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn cc_range_u32_avx512(
    a: *const c_void,
    n: u32,
    lo: u64,
    span: u64,
    bits: *mut u64,
) {
    // SAFETY: AVX-512 enabled.
    unsafe {
        call_range_u::<u32>(a, n, bits, |s, b| {
            range_u32_avx512(s, lo as u32, span as u32, b)
        })
    };
}

#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn cc_range_u64_avx512(
    a: *const c_void,
    n: u32,
    lo: u64,
    span: u64,
    bits: *mut u64,
) {
    // SAFETY: AVX-512 enabled.
    unsafe { call_range_u::<u64>(a, n, bits, |s, b| range_u64_avx512(s, lo, span, b)) };
}

#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn cc_for_i64_u8_avx512(
    a: *const c_void,
    n: u32,
    base: i64,
    dst: *mut i64,
) {
    // SAFETY: AVX-512 enabled.
    unsafe { call_for_i64_u::<u8>(a, n, base, dst, |s, b, d| for_i64_u8_avx512(s, b, d)) };
}

#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn cc_for_i64_u16_avx512(
    a: *const c_void,
    n: u32,
    base: i64,
    dst: *mut i64,
) {
    // SAFETY: AVX-512 enabled.
    unsafe { call_for_i64_u::<u16>(a, n, base, dst, |s, b, d| for_i64_u16_avx512(s, b, d)) };
}

#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn cc_for_i64_u32_avx512(
    a: *const c_void,
    n: u32,
    base: i64,
    dst: *mut i64,
) {
    // SAFETY: AVX-512 enabled.
    unsafe { call_for_i64_u::<u32>(a, n, base, dst, |s, b, d| for_i64_u32_avx512(s, b, d)) };
}

#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn cc_for_i64_u64_avx512(
    a: *const c_void,
    n: u32,
    base: i64,
    dst: *mut i64,
) {
    // SAFETY: AVX-512 enabled.
    unsafe { call_for_i64_u::<u64>(a, n, base, dst, |s, b, d| for_i64_u64_avx512(s, b, d)) };
}

#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn cc_gather_u32_avx512(
    a: *const u32,
    idx: *const u32,
    n: u32,
    dst: *mut u32,
) {
    // SAFETY: AVX-512 enabled; caller guarantees every `idx[i]` is valid in `a`.
    unsafe {
        let mut i = 0u32;
        while i + 16 <= n {
            let vi = _mm512_loadu_si512(idx.add(i as usize).cast());
            let g = _mm512_i32gather_epi32::<4>(vi, a.cast());
            _mm512_storeu_si512(dst.add(i as usize).cast(), g);
            i += 16;
        }
        if i < n {
            let k = _bzhi_u64(u64::MAX, n - i) as __mmask16;
            let vi = _mm512_maskz_loadu_epi32(k, idx.add(i as usize).cast());
            let g = _mm512_mask_i32gather_epi32::<4>(_mm512_setzero_si512(), k, vi, a.cast());
            _mm512_mask_storeu_epi32(dst.add(i as usize).cast(), k, g);
        }
    }
}

#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn cc_f8_from_keys_avx512(a: *mut i64, n: u32) {
    if n == 0 {
        return;
    }
    // SAFETY: AVX-512 enabled.
    unsafe { alp_f8_from_keys_avx512(slice::from_raw_parts_mut(a, n as usize)) };
}

#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn cc_bytes_to_bits_avx512(flags: *const u8, n: u32, invert: bool, out: *mut u8) {
    if n == 0 {
        return;
    }
    // SAFETY: AVX-512 enabled.
    unsafe {
        bytes_to_bits_avx512(
            slice::from_raw_parts(flags, n as usize),
            invert,
            slice::from_raw_parts_mut(out, (n as usize).div_ceil(8)),
        );
    }
}

#[inline(never)]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn cc_count_nonzero_u8_avx512(a: *const u8, n: u32) -> u32 {
    if n == 0 {
        return 0;
    }
    // SAFETY: AVX-512 enabled.
    unsafe { count_nonzero_u8_avx512(slice::from_raw_parts(a, n as usize)) }
}

pub(crate) const CODEC_TABLE_AVX512: SiftCcKernels = SiftCcKernels {
    unpack32: cc_unpack32_avx512,
    pack32: cc_pack32_avx512,
    i64_stats_delta: cc_i64_stats_delta_avx2,
    sub_base_u32: cc_sub_base_u32_avx2,
    delta_u32: cc_delta_u32_avx2,
    unpack_range32: cc_unpack_range32_avx512,
    prefix32: cc_prefix32_avx2,
    prefix64: cc_prefix64_avx2,
    max32: cc_max32_avx512,
    alp_keys_f8: cc_alp_keys_f8_avx512,
    alp_keys_f4: cc_alp_keys_f4_avx512,
    rle_expand32: cc_rle_expand32_avx512,
    scale32: cc_scale32_avx512,
    scale64: cc_scale64_avx512,
    alp_f8: cc_alp_f8_avx512,
    alp_f4: cc_alp_f4_avx512,
    range: [
        cc_range_u8_avx512,
        cc_range_u16_avx512,
        cc_range_u32_avx512,
        cc_range_u64_avx512,
    ],
    for_i64: [
        cc_for_i64_u8_avx512,
        cc_for_i64_u16_avx512,
        cc_for_i64_u32_avx512,
        cc_for_i64_u64_avx512,
    ],
    for_i64_sel: [
        cc_for_sel_u8_sc,
        cc_for_sel_u16_sc,
        cc_for_sel_u32_sc,
        cc_for_sel_u64_avx2,
    ],
    gather_u32: cc_gather_u32_avx512,
    f8_from_keys: cc_f8_from_keys_avx512,
    bss_decode_f8: cc_bss_decode_f8_avx2,
    bss_encode_f8: cc_bss_encode_f8_avx2,
    bytes_to_bits: cc_bytes_to_bits_avx512,
    count_nonzero_u8: cc_count_nonzero_u8_avx512,
    alprd_decode_f8: cc_alprd_decode_f8_avx2,
};
