//! x86-64 AVX2 column chunk codec kernels replacing `src/col/codec/avx2.c`.

#![cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]

use core::arch::x86_64::*;
use core::ffi::c_void;
use core::slice;

use sift_simd::bits::{bytes_to_bits_avx2, count_nonzero_u8_avx2};
use sift_simd::codec::{
    alp_f8_from_keys_avx2, alprd_decode_f8_avx2, bss_decode_f8_avx2, bss_encode_f8_avx2,
    delta_u32_avx2, for_i64_u8_avx2, for_i64_u16_avx2, for_i64_u32_avx2, for_i64_u64_avx2,
    i64_stats_delta_avx2, max32_avx2, pack32_avx2, prefix32_avx2, prefix64_avx2, range_u8_avx2,
    range_u16_avx2, range_u32_avx2, range_u64_avx2, sub_base_u32_avx2, unpack32_avx2,
};

use super::codec_kern::{
    SiftCcKernels, call_alprd_f8, call_for_i64_u, call_pack32, call_range_u, call_stats_delta,
    call_unpack32, cc_alp_f4_sc, cc_alp_f8_sc, cc_alp_keys_f4_sc, cc_alp_keys_f8_sc,
    cc_for_sel_u8_sc, cc_for_sel_u16_sc, cc_for_sel_u32_sc, cc_scale32_sc, cc_scale64_sc,
    scale_vec, unpack_range32_rows,
};

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn cc_unpack32_avx2(
    src: *const u32,
    w: u32,
    rows: u32,
    base: u32,
    dst: *mut u32,
) {
    // SAFETY: AVX2 enabled; forwards validated pointers.
    unsafe {
        call_unpack32(src, w, rows, base, dst, |s, w, r, b, d| {
            unpack32_avx2(s, w, r, b, d)
        })
    };
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn cc_pack32_avx2(src: *const u32, w: u32, rows: u32, dst: *mut u32) {
    // SAFETY: AVX2 enabled; forwards validated pointers.
    unsafe { call_pack32(src, w, rows, dst, |s, w, r, d| pack32_avx2(s, w, r, d)) };
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn cc_i64_stats_delta_avx2(
    v: *const i64,
    n: u32,
    mn: *mut i64,
    mx: *mut i64,
    dmin: *mut i64,
    dmax: *mut i64,
    nruns: *mut u32,
) {
    // SAFETY: AVX2 enabled; forwards validated pointers.
    unsafe { call_stats_delta(v, n, mn, mx, dmin, dmax, nruns, |s| i64_stats_delta_avx2(s)) };
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn cc_sub_base_u32_avx2(
    v: *const i64,
    n: u32,
    base: i64,
    dst: *mut u32,
) {
    if n == 0 {
        return;
    }
    // SAFETY: AVX2 enabled; caller guarantees `v` and `dst` hold `n` elements.
    unsafe {
        sub_base_u32_avx2(
            slice::from_raw_parts(v, n as usize),
            base,
            slice::from_raw_parts_mut(dst, n as usize),
        );
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn cc_delta_u32_avx2(v: *const i64, n: u32, dmin: i64, dst: *mut u32) {
    if n == 0 {
        return;
    }
    // SAFETY: AVX2 enabled; caller guarantees `v` and `dst` hold `n` elements.
    unsafe {
        delta_u32_avx2(
            slice::from_raw_parts(v, n as usize),
            dmin,
            slice::from_raw_parts_mut(dst, n as usize),
        );
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn cc_unpack_range32_avx2(
    src: *const u32,
    w: u32,
    rows: u32,
    lo: u32,
    span: u32,
    bits: *mut u64,
) {
    // SAFETY: AVX2 enabled.
    unsafe {
        let mask_v = _mm256_set1_epi32((if w >= 32 { u32::MAX } else { (1u32 << w) - 1 }) as i32);
        let add_v = _mm256_set1_epi32(0u32.wrapping_sub(lo).wrapping_sub(0x8000_0000) as i32);
        let span_s = _mm256_set1_epi32((span ^ 0x8000_0000) as i32);
        unpack_range32_rows(src, w, rows, lo, span, bits, |a, s, cross| {
            let sh_r = _mm_cvtsi32_si128(s as i32);
            let sh_l = _mm_cvtsi32_si128((32 - s) as i32);
            let mut m = 0u32;
            for q in 0..4usize {
                let mut x = _mm256_srl_epi32(_mm256_loadu_si256(a.add(q * 8).cast()), sh_r);
                if cross {
                    x = _mm256_or_si256(
                        x,
                        _mm256_sll_epi32(_mm256_loadu_si256(a.add(32 + q * 8).cast()), sh_l),
                    );
                }
                let v = _mm256_add_epi32(_mm256_and_si256(x, mask_v), add_v);
                let le_bits =
                    (!(_mm256_movemask_ps(_mm256_castsi256_ps(_mm256_cmpgt_epi32(v, span_s)))
                        as u32))
                        & 0xFF;
                m |= le_bits << (q * 8);
            }
            m
        });
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn cc_prefix32_avx2(
    a: *const u32,
    n: u32,
    dst: *mut u32,
    first: u32,
    add: u32,
) {
    if n == 0 {
        return;
    }
    // SAFETY: AVX2 enabled; caller guarantees `a` and `dst` hold `n` elements.
    unsafe {
        prefix32_avx2(
            slice::from_raw_parts(a, n as usize),
            slice::from_raw_parts_mut(dst, n as usize),
            first,
            add,
        );
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn cc_prefix64_avx2(
    a: *const u32,
    n: u32,
    dst: *mut i64,
    first: i64,
    add: i64,
) {
    if n == 0 {
        return;
    }
    // SAFETY: AVX2 enabled; caller guarantees `a` and `dst` hold `n` elements.
    unsafe {
        prefix64_avx2(
            slice::from_raw_parts(a, n as usize),
            slice::from_raw_parts_mut(dst, n as usize),
            first,
            add,
        );
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn cc_max32_avx2(a: *const u32, n: u32) -> u32 {
    if n == 0 {
        return 0;
    }
    // SAFETY: AVX2 enabled; caller guarantees `a` holds `n` u32s.
    unsafe { max32_avx2(slice::from_raw_parts(a, n as usize)) }
}

#[inline(always)]
unsafe fn alp_put_avx2(dst: *mut i64, d: __m256d, keys: bool) {
    // SAFETY: called inside AVX2 target feature; `dst` has 4 i64s.
    unsafe {
        let mut b = _mm256_castpd_si256(d);
        if keys {
            let neg = _mm256_cmpgt_epi64(_mm256_setzero_si256(), b);
            b = _mm256_xor_si256(b, _mm256_srli_epi64::<1>(neg));
        }
        _mm256_storeu_si256(dst.cast(), b);
    }
}

#[inline(always)]
unsafe fn alp_run_f8_avx2(
    dst: *mut i64,
    u: *const u32,
    n: u32,
    dbase: i64,
    div: f64,
    keys: bool,
) -> u32 {
    let mut i = 0u32;
    // SAFETY: called inside AVX2 target feature.
    unsafe {
        let sign = _mm_set1_epi32(i32::MIN);
        let bias = _mm256_set1_pd(2_147_483_648.0 + (dbase as f64));
        let vdiv = _mm256_set1_pd(div);
        while i + 4 <= n {
            let x = _mm_xor_si128(_mm_loadu_si128(u.add(i as usize).cast()), sign);
            let d = _mm256_div_pd(_mm256_add_pd(_mm256_cvtepi32_pd(x), bias), vdiv);
            alp_put_avx2(dst.add(i as usize), d, keys);
            i += 4;
        }
    }
    i
}

#[inline(always)]
unsafe fn alp_run_f4_avx2(
    dst: *mut i64,
    u: *const u32,
    n: u32,
    dbase: i64,
    div: f32,
    keys: bool,
) -> u32 {
    let mut i = 0u32;
    // SAFETY: called inside AVX2 target feature.
    unsafe {
        let vb = _mm256_set1_epi32(dbase as u32 as i32);
        let vdiv = _mm256_set1_ps(div);
        while i + 8 <= n {
            let q = _mm256_div_ps(
                _mm256_cvtepi32_ps(_mm256_add_epi32(
                    _mm256_loadu_si256(u.add(i as usize).cast()),
                    vb,
                )),
                vdiv,
            );
            let p = dst.add(i as usize);
            alp_put_avx2(p, _mm256_cvtps_pd(_mm256_castps256_ps128(q)), keys);
            alp_put_avx2(
                p.add(4),
                _mm256_cvtps_pd(_mm256_extractf128_ps::<1>(q)),
                keys,
            );
            i += 8;
        }
    }
    i
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn cc_alp_keys_f8_avx2(
    dst: *mut i64,
    u: *const u32,
    n: u32,
    dbase: i64,
    div: f64,
) {
    // SAFETY: AVX2 enabled; caller guarantees `u` and `dst` hold `n` elements.
    unsafe {
        let i = alp_run_f8_avx2(dst, u, n, dbase, div, true);
        cc_alp_keys_f8_sc(dst.add(i as usize), u.add(i as usize), n - i, dbase, div);
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn cc_alp_keys_f4_avx2(
    dst: *mut i64,
    u: *const u32,
    n: u32,
    dbase: i64,
    div: f32,
) {
    // SAFETY: AVX2 enabled; caller guarantees `u` and `dst` hold `n` elements.
    unsafe {
        let i = alp_run_f4_avx2(dst, u, n, dbase, div, true);
        cc_alp_keys_f4_sc(dst.add(i as usize), u.add(i as usize), n - i, dbase, div);
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn cc_alp_f8_avx2(dst: *mut f64, u: *const u32, n: u32, dbase: i64, div: f64) {
    // SAFETY: AVX2 enabled; caller guarantees `u` and `dst` hold `n` elements.
    unsafe {
        let i = alp_run_f8_avx2(dst.cast(), u, n, dbase, div, false);
        cc_alp_f8_sc(dst.add(i as usize), u.add(i as usize), n - i, dbase, div);
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn cc_alp_f4_avx2(dst: *mut f64, u: *const u32, n: u32, dbase: i64, div: f32) {
    // SAFETY: AVX2 enabled; caller guarantees `u` and `dst` hold `n` elements.
    unsafe {
        let i = alp_run_f4_avx2(dst.cast(), u, n, dbase, div, false);
        cc_alp_f4_sc(dst.add(i as usize), u.add(i as usize), n - i, dbase, div);
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn cc_rle_expand32_avx2(
    vals: *const u32,
    lens: *const u32,
    nruns: u32,
    mut dst: *mut u32,
) {
    // SAFETY: AVX2 enabled; caller allocates `SIFT_COL_PAD` trailing bytes on `dst`.
    unsafe {
        for r in 0..(nruns as usize) {
            let v = _mm256_set1_epi32(*vals.add(r) as i32);
            let len = *lens.add(r) as usize;
            let mut k = 0usize;
            while k < len {
                _mm256_storeu_si256(dst.add(k).cast(), v);
                k += 8;
            }
            dst = dst.add(len);
        }
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn cc_scale32_avx2(a: *mut u32, n: u32, base: u32, mul: u32) {
    // SAFETY: AVX2 enabled; caller guarantees `a` holds `n` u32s.
    unsafe {
        let vb = _mm256_set1_epi32(base as i32);
        let vm = _mm256_set1_epi32(mul as i32);
        scale_vec::<u32, 8>(
            a,
            n,
            |p| {
                _mm256_storeu_si256(
                    p.cast(),
                    _mm256_add_epi32(_mm256_mullo_epi32(_mm256_loadu_si256(p.cast()), vm), vb),
                )
            },
            |p, rem| cc_scale32_sc(p, rem, base, mul),
        );
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn cc_scale64_avx2(a: *mut i64, n: u32, base: i64, mul: i64) {
    // SAFETY: forwards to scalar (AVX2 has no native 64-bit integer multiply).
    unsafe { cc_scale64_sc(a, n, base, mul) };
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn cc_range_u8_avx2(
    a: *const c_void,
    n: u32,
    lo: u64,
    span: u64,
    bits: *mut u64,
) {
    // SAFETY: AVX2 enabled.
    unsafe { call_range_u::<u8>(a, n, bits, |s, b| range_u8_avx2(s, lo as u8, span as u8, b)) };
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn cc_range_u16_avx2(
    a: *const c_void,
    n: u32,
    lo: u64,
    span: u64,
    bits: *mut u64,
) {
    // SAFETY: AVX2 enabled.
    unsafe {
        call_range_u::<u16>(a, n, bits, |s, b| {
            range_u16_avx2(s, lo as u16, span as u16, b)
        })
    };
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn cc_range_u32_avx2(
    a: *const c_void,
    n: u32,
    lo: u64,
    span: u64,
    bits: *mut u64,
) {
    // SAFETY: AVX2 enabled.
    unsafe {
        call_range_u::<u32>(a, n, bits, |s, b| {
            range_u32_avx2(s, lo as u32, span as u32, b)
        })
    };
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn cc_range_u64_avx2(
    a: *const c_void,
    n: u32,
    lo: u64,
    span: u64,
    bits: *mut u64,
) {
    // SAFETY: AVX2 enabled.
    unsafe { call_range_u::<u64>(a, n, bits, |s, b| range_u64_avx2(s, lo, span, b)) };
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn cc_for_i64_u8_avx2(
    a: *const c_void,
    n: u32,
    base: i64,
    dst: *mut i64,
) {
    // SAFETY: AVX2 enabled.
    unsafe { call_for_i64_u::<u8>(a, n, base, dst, |s, b, d| for_i64_u8_avx2(s, b, d)) };
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn cc_for_i64_u16_avx2(
    a: *const c_void,
    n: u32,
    base: i64,
    dst: *mut i64,
) {
    // SAFETY: AVX2 enabled.
    unsafe { call_for_i64_u::<u16>(a, n, base, dst, |s, b, d| for_i64_u16_avx2(s, b, d)) };
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn cc_for_i64_u32_avx2(
    a: *const c_void,
    n: u32,
    base: i64,
    dst: *mut i64,
) {
    // SAFETY: AVX2 enabled.
    unsafe { call_for_i64_u::<u32>(a, n, base, dst, |s, b, d| for_i64_u32_avx2(s, b, d)) };
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn cc_for_i64_u64_avx2(
    a: *const c_void,
    n: u32,
    base: i64,
    dst: *mut i64,
) {
    // SAFETY: AVX2 enabled.
    unsafe { call_for_i64_u::<u64>(a, n, base, dst, |s, b, d| for_i64_u64_avx2(s, b, d)) };
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn cc_for_sel_u64_avx2(
    a: *const c_void,
    idx: *const u32,
    n: u32,
    base: i64,
    dst: *mut i64,
) {
    let p = a.cast::<u64>();
    // SAFETY: AVX2 enabled; caller guarantees every `idx[i]` is valid in `a`.
    unsafe {
        let vb = _mm256_set1_epi64x(base);
        let mut i = 0usize;
        let len = n as usize;
        while i + 4 <= len {
            let vi = _mm_loadu_si128(idx.add(i).cast());
            let g = _mm256_i32gather_epi64::<8>(p.cast::<i64>(), vi);
            _mm256_storeu_si256(dst.add(i).cast(), _mm256_add_epi64(g, vb));
            i += 4;
        }
        while i < len {
            *dst.add(i) = (base as u64).wrapping_add(*p.add(*idx.add(i) as usize)) as i64;
            i += 1;
        }
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn cc_gather_u32_avx2(
    a: *const u32,
    idx: *const u32,
    n: u32,
    dst: *mut u32,
) {
    // SAFETY: AVX2 enabled; caller guarantees every `idx[i]` is valid in `a`.
    unsafe {
        let mut i = 0usize;
        let len = n as usize;
        while i + 8 <= len {
            let vi = _mm256_loadu_si256(idx.add(i).cast());
            let g = _mm256_i32gather_epi32::<4>(a.cast::<i32>(), vi);
            _mm256_storeu_si256(dst.add(i).cast(), g);
            i += 8;
        }
        while i < len {
            *dst.add(i) = *a.add(*idx.add(i) as usize);
            i += 1;
        }
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn cc_f8_from_keys_avx2(a: *mut i64, n: u32) {
    if n == 0 {
        return;
    }
    // SAFETY: AVX2 enabled; `a` holds `n` i64s.
    unsafe { alp_f8_from_keys_avx2(slice::from_raw_parts_mut(a, n as usize)) };
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn cc_bss_decode_f8_avx2(
    planes: *const u8,
    nvals: u32,
    k0: u32,
    n: u32,
    out: *mut f64,
) {
    if n == 0 {
        return;
    }
    // SAFETY: AVX2 enabled; `planes` holds `8 * nvals` bytes, `out` holds `n` f64s.
    unsafe {
        bss_decode_f8_avx2(
            slice::from_raw_parts(planes, 8 * (nvals as usize)),
            nvals as usize,
            k0 as usize,
            slice::from_raw_parts_mut(out, n as usize),
        );
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn cc_bss_encode_f8_avx2(vals: *const f64, n: u32, planes: *mut u8) {
    if n == 0 {
        return;
    }
    // SAFETY: AVX2 enabled; `vals` holds `n` f64s, `planes` holds `8 * n` bytes.
    unsafe {
        bss_encode_f8_avx2(
            slice::from_raw_parts(vals, n as usize),
            slice::from_raw_parts_mut(planes, 8 * (n as usize)),
        );
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn cc_bytes_to_bits_avx2(flags: *const u8, n: u32, invert: bool, out: *mut u8) {
    if n == 0 {
        return;
    }
    // SAFETY: AVX2 enabled; `flags` holds `n` bytes, `out` holds `ceil(n / 8)` bytes.
    unsafe {
        bytes_to_bits_avx2(
            slice::from_raw_parts(flags, n as usize),
            invert,
            slice::from_raw_parts_mut(out, (n as usize).div_ceil(8)),
        );
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn cc_count_nonzero_u8_avx2(a: *const u8, n: u32) -> u32 {
    if n == 0 {
        return 0;
    }
    // SAFETY: AVX2 enabled; `a` holds `n` bytes.
    unsafe { count_nonzero_u8_avx2(slice::from_raw_parts(a, n as usize)) }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn cc_alprd_decode_f8_avx2(
    codes: *const u8,
    clen: u64,
    rights: *const u8,
    rlen: u64,
    dict: *const u16,
    nd: u8,
    rb: u8,
    tz: u8,
    k0: u32,
    n: u32,
    out: *mut f64,
) -> bool {
    // SAFETY: AVX2 enabled; forwards validated arguments.
    unsafe {
        call_alprd_f8(
            codes,
            clen,
            rights,
            rlen,
            dict,
            nd,
            rb,
            tz,
            k0,
            n,
            out,
            |c, r, d, nd, rb, tz, k0, o| alprd_decode_f8_avx2(c, r, d, nd, rb, tz, k0, o),
        )
    }
}

pub(crate) const CODEC_TABLE_AVX2: SiftCcKernels = SiftCcKernels {
    unpack32: cc_unpack32_avx2,
    pack32: cc_pack32_avx2,
    i64_stats_delta: cc_i64_stats_delta_avx2,
    sub_base_u32: cc_sub_base_u32_avx2,
    delta_u32: cc_delta_u32_avx2,
    unpack_range32: cc_unpack_range32_avx2,
    prefix32: cc_prefix32_avx2,
    prefix64: cc_prefix64_avx2,
    max32: cc_max32_avx2,
    alp_keys_f8: cc_alp_keys_f8_avx2,
    alp_keys_f4: cc_alp_keys_f4_avx2,
    rle_expand32: cc_rle_expand32_avx2,
    scale32: cc_scale32_avx2,
    scale64: cc_scale64_avx2,
    alp_f8: cc_alp_f8_avx2,
    alp_f4: cc_alp_f4_avx2,
    range: [
        cc_range_u8_avx2,
        cc_range_u16_avx2,
        cc_range_u32_avx2,
        cc_range_u64_avx2,
    ],
    for_i64: [
        cc_for_i64_u8_avx2,
        cc_for_i64_u16_avx2,
        cc_for_i64_u32_avx2,
        cc_for_i64_u64_avx2,
    ],
    for_i64_sel: [
        cc_for_sel_u8_sc,
        cc_for_sel_u16_sc,
        cc_for_sel_u32_sc,
        cc_for_sel_u64_avx2,
    ],
    gather_u32: cc_gather_u32_avx2,
    f8_from_keys: cc_f8_from_keys_avx2,
    bss_decode_f8: cc_bss_decode_f8_avx2,
    bss_encode_f8: cc_bss_encode_f8_avx2,
    bytes_to_bits: cc_bytes_to_bits_avx2,
    count_nonzero_u8: cc_count_nonzero_u8_avx2,
    alprd_decode_f8: cc_alprd_decode_f8_avx2,
};
