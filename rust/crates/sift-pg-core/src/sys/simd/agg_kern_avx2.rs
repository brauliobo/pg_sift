//! x86-64 AVX2 aggregation kernels replacing `src/agg/kern/avx2*.c`.

#![cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]

use core::arch::x86_64::*;
use core::slice;

use sift_simd::agg::{
    cmp_f64_avx2, cmp_i32_avx2, cmp_i64_avx2, hash_i64_avx2, in_set_i64_avx2, minmax_f64_avx2,
    minmax_i64_avx2, sum_f64_avx2, sum_i64_avx2,
};
use sift_simd::bits::mask_to_sel16_avx2;

use super::agg_kern::{
    SiftAggKernels, SiftI128, ak_nw, call_hash_i64_sel, call_in_set, call_minmax, call_sum_f64,
    call_sum_i64, cmp_op_of, def_sbbf_slots, mask_op_vec,
};
use super::agg_kern_scalar::{
    ak_cmp_i128_sc, ak_cmp_strview_eq_sc, ak_cmp2_f64_sc, ak_cmp2_i32_sc, ak_cmp2_i64_sc,
    ak_count_gid_sc, ak_dict_pair_gid_sc, ak_hash_i32_sc, ak_hash_i128_sc, ak_hash_strview_sc,
    ak_lin_i64_sc, ak_lut_u32_sc, ak_minmax_gid_f64_sc, ak_minmax_gid_i64_sc, ak_minmax_i32_sc,
    ak_minmax_i128_sc, ak_mulw_i64_sc, ak_stream_run_ne_i64_sc, ak_sum_gid_f64_fast_sc,
    ak_sum_gid_i32_sc, ak_sum_gid_i64_sc, ak_sum_gid_i64_to_i128_sc, ak_sum_gid_i128_sc,
    ak_sum_i32_sc, ak_sum_i128_sc,
};

#[inline(always)]
unsafe fn mask_op_avx2(
    dst: *mut u64,
    a: *const u64,
    b: *const u64,
    c: *const u64,
    n: u16,
    andn: bool,
) -> u16 {
    // SAFETY: AVX2+POPCNT enabled.
    unsafe {
        mask_op_vec::<__m256i, u64, 4>(
            dst,
            a,
            b,
            c,
            n,
            andn,
            0u64,
            |p| _mm256_loadu_si256(p.cast()),
            |p, v| _mm256_storeu_si256(p.cast(), v),
            |x, y| _mm256_and_si256(x, y),
            |x, y| _mm256_andnot_si256(x, y),
            |pc, x| {
                *pc += (_popcnt64(_mm256_extract_epi64::<0>(x))
                    + _popcnt64(_mm256_extract_epi64::<1>(x))
                    + _popcnt64(_mm256_extract_epi64::<2>(x))
                    + _popcnt64(_mm256_extract_epi64::<3>(x))) as u64;
            },
            |pc| pc,
        )
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn ak_mask_andn_del_avx2(dst: *mut u64, del: *const u64, n: u16) -> u16 {
    // SAFETY: AVX2 enabled.
    unsafe { mask_op_avx2(dst, dst, del, core::ptr::null(), n, true) }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn ak_mask_and_avx2(dst: *mut u64, a: *const u64, b: *const u64, n: u16) -> u16 {
    // SAFETY: AVX2 enabled.
    unsafe { mask_op_avx2(dst, a, b, core::ptr::null(), n, false) }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn ak_mask_to_sel16_avx2(sel: *mut u16, mask: *const u64, n: u16) -> u16 {
    if n == 0 {
        return 0;
    }
    // SAFETY: AVX2 enabled; caller allocates `n + SIFT_SEL_SLACK` entries on `sel`.
    unsafe {
        mask_to_sel16_avx2(
            slice::from_raw_parts_mut(sel, (n as usize) + 8),
            slice::from_raw_parts(mask, ak_nw(n)),
            n,
        )
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn ak_key_present_apply_avx2(
    dst: *mut u64,
    kp: *const u64,
    doc_valid: *const u64,
    n: u16,
    negate: bool,
) -> u16 {
    // SAFETY: AVX2 enabled.
    unsafe {
        if negate {
            mask_op_avx2(dst, dst, kp, doc_valid, n, true)
        } else {
            mask_op_avx2(dst, dst, kp, core::ptr::null(), n, false)
        }
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn ak_cmp_i32_avx2(out: *mut u64, v: *const i32, n: u16, op: u32, c: i32) {
    if n == 0 {
        return;
    }
    // SAFETY: AVX2 enabled.
    unsafe {
        cmp_i32_avx2(
            slice::from_raw_parts_mut(out, ak_nw(n)),
            slice::from_raw_parts(v, n as usize),
            cmp_op_of(op),
            c,
        );
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn ak_cmp_i64_avx2(out: *mut u64, v: *const i64, n: u16, op: u32, c: i64) {
    if n == 0 {
        return;
    }
    // SAFETY: AVX2 enabled.
    unsafe {
        cmp_i64_avx2(
            slice::from_raw_parts_mut(out, ak_nw(n)),
            slice::from_raw_parts(v, n as usize),
            cmp_op_of(op),
            c,
        );
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn ak_cmp_f64_avx2(out: *mut u64, v: *const f64, n: u16, op: u32, c: f64) {
    if n == 0 {
        return;
    }
    // SAFETY: AVX2 enabled.
    unsafe {
        cmp_f64_avx2(
            slice::from_raw_parts_mut(out, ak_nw(n)),
            slice::from_raw_parts(v, n as usize),
            cmp_op_of(op),
            c,
        );
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn ak_in_set_i64_avx2(
    out: *mut u64,
    v: *const i64,
    n: u16,
    set: *const i64,
    nset: u8,
) {
    // SAFETY: AVX2 enabled.
    unsafe { call_in_set(out, v, n, set, nset, |o, v, s| in_set_i64_avx2(o, v, s)) };
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn ak_hash_i64_avx2(
    h: *mut u64,
    v: *const i64,
    sel: *const u16,
    n: u16,
    mix: bool,
) {
    // SAFETY: AVX2 enabled.
    unsafe { call_hash_i64_sel(h, v, sel, n, mix, |h, v, s, m| hash_i64_avx2(h, v, s, m)) };
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn ak_sum_i64_to_i128_avx2(
    v: *const i64,
    mask: *const u64,
    n: u16,
    init: SiftI128,
) -> SiftI128 {
    // SAFETY: AVX2 enabled.
    unsafe { call_sum_i64(v, mask, n, init, |v, m| sum_i64_avx2(v, m)) }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn ak_sum_i64_checked_avx2(
    v: *const i64,
    mask: *const u64,
    n: u16,
    out: *mut i64,
) -> bool {
    // SAFETY: AVX2 enabled.
    let s = unsafe { ak_sum_i64_to_i128_avx2(v, mask, n, SiftI128::default()) };
    if s.hi != ((s.lo as i64) >> 63) {
        return false;
    }
    // SAFETY: caller guarantees `out` is writable.
    unsafe { *out = s.lo as i64 };
    true
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn ak_sum_f64_fast_avx2(
    v: *const f64,
    mask: *const u64,
    n: u16,
    init: f64,
) -> f64 {
    // SAFETY: AVX2 enabled.
    unsafe { call_sum_f64(v, mask, n, init, |v, m, i| sum_f64_avx2(v, m, i)) }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn ak_minmax_i64_avx2(
    mn: *mut i64,
    mx: *mut i64,
    v: *const i64,
    mask: *const u64,
    n: u16,
) -> bool {
    // SAFETY: AVX2 enabled.
    unsafe { call_minmax(mn, mx, v, mask, n, |v, m| minmax_i64_avx2(v, m)) }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn ak_minmax_f64_avx2(
    mn: *mut f64,
    mx: *mut f64,
    v: *const f64,
    mask: *const u64,
    n: u16,
) -> bool {
    // SAFETY: AVX2 enabled.
    unsafe { call_minmax(mn, mx, v, mask, n, |v, m| minmax_f64_avx2(v, m)) }
}

def_sbbf_slots!(
    sbbf_avx2,
    sift_abi::SIFT_SIMD_AVX2,
    super::ak_mask_and_avx2,
    super::ak_cmp_i64_avx2,
    super::ak_hash_i64_avx2
);

pub(crate) const AGG_TABLE_AVX2: SiftAggKernels = SiftAggKernels {
    mask_andn_del: ak_mask_andn_del_avx2,
    mask_and: ak_mask_and_avx2,
    mask_to_sel16: ak_mask_to_sel16_avx2,
    key_present_apply: ak_key_present_apply_avx2,
    cmp_i32: ak_cmp_i32_avx2,
    cmp_i64: ak_cmp_i64_avx2,
    cmp_f64: ak_cmp_f64_avx2,
    cmp_i128: ak_cmp_i128_sc,
    cmp2_i32: ak_cmp2_i32_sc,
    cmp2_i64: ak_cmp2_i64_sc,
    cmp2_f64: ak_cmp2_f64_sc,
    lut_u32: ak_lut_u32_sc,
    in_set_i64: ak_in_set_i64_avx2,
    cmp_strview_eq: ak_cmp_strview_eq_sc,
    stream_run_ne_i64: ak_stream_run_ne_i64_sc,
    hash_i32: ak_hash_i32_sc,
    hash_i64: ak_hash_i64_avx2,
    hash_i128: ak_hash_i128_sc,
    hash_strview: ak_hash_strview_sc,
    sum_i32: ak_sum_i32_sc,
    sum_i64_checked: ak_sum_i64_checked_avx2,
    sum_i64_to_i128: ak_sum_i64_to_i128_avx2,
    sum_i128: ak_sum_i128_sc,
    sum_f64_fast: ak_sum_f64_fast_avx2,
    minmax_i32: ak_minmax_i32_sc,
    minmax_i64: ak_minmax_i64_avx2,
    minmax_i128: ak_minmax_i128_sc,
    minmax_f64: ak_minmax_f64_avx2,
    count_gid: ak_count_gid_sc,
    sum_gid_i32: ak_sum_gid_i32_sc,
    sum_gid_i64: ak_sum_gid_i64_sc,
    sum_gid_i64_to_i128: ak_sum_gid_i64_to_i128_sc,
    sum_gid_i128: ak_sum_gid_i128_sc,
    sum_gid_f64_fast: ak_sum_gid_f64_fast_sc,
    minmax_gid_i64: ak_minmax_gid_i64_sc,
    minmax_gid_f64: ak_minmax_gid_f64_sc,
    lin_i64: ak_lin_i64_sc,
    mulw_i64: ak_mulw_i64_sc,
    mask_and_gran: sbbf_avx2::mask_and_gran,
    dict_pair_gid: ak_dict_pair_gid_sc,
    sbbf_probe_any: sbbf_avx2::sbbf_probe_any,
    sbbf_probe_all: sbbf_avx2::sbbf_probe_all,
    sbbf_probe_vec_hash: sbbf_avx2::sbbf_probe_vec_hash,
    sbbf_probe_vec_i64: sbbf_avx2::sbbf_probe_vec_i64,
};
