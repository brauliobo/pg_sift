//! x86-64 AVX-512 aggregation kernels replacing `src/agg/kern/avx512*.c`.

#![cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]

use core::arch::x86_64::*;
use core::slice;

use sift_simd::agg::{
    cmp_f64_avx512, cmp_i32_avx512, cmp_i64_avx512, hash_i64_avx512, in_set_i64_avx512,
    minmax_i64_avx512, sum_f64_avx512, sum_i64_avx512,
};
use sift_simd::bits::mask_to_sel16_avx512;

use super::agg_kern::{
    SiftAggKernels, SiftI128, ak_nw, call_hash_i64_sel, call_in_set, call_minmax, call_sum_f64,
    call_sum_i64, cmp_op_of, def_sbbf_slots, mask_op_vec,
};
use super::agg_kern_avx2::ak_minmax_f64_avx2;
use super::agg_kern_scalar::{
    ak_cmp_i128_sc, ak_cmp_strview_eq_sc, ak_cmp2_f64_sc, ak_cmp2_i32_sc, ak_cmp2_i64_sc,
    ak_count_gid_sc, ak_dict_pair_gid_sc, ak_hash_i32_sc, ak_hash_i128_sc, ak_hash_strview_sc,
    ak_lut_u32_sc, ak_minmax_gid_f64_sc, ak_minmax_gid_i64_sc, ak_minmax_i32_sc, ak_minmax_i128_sc,
    ak_stream_run_ne_i64_sc, ak_sum_gid_f64_fast_sc, ak_sum_gid_i32_sc, ak_sum_gid_i64_sc,
    ak_sum_gid_i64_to_i128_sc, ak_sum_gid_i128_sc, ak_sum_i32_sc, ak_sum_i128_sc,
};

#[inline(always)]
unsafe fn mask_op_avx512(
    dst: *mut u64,
    a: *const u64,
    b: *const u64,
    c: *const u64,
    n: u16,
    andn: bool,
) -> u16 {
    // SAFETY: AVX-512 VPOPCNTDQ enabled.
    unsafe {
        mask_op_vec::<__m512i, __m512i, 8>(
            dst,
            a,
            b,
            c,
            n,
            andn,
            _mm512_setzero_si512(),
            |p| _mm512_loadu_si512(p.cast()),
            |p, v| _mm512_storeu_si512(p.cast(), v),
            |x, y| _mm512_and_si512(x, y),
            |x, y| _mm512_andnot_si512(x, y),
            |acc, x| *acc = _mm512_add_epi64(*acc, _mm512_popcnt_epi64(x)),
            |acc| _mm512_reduce_add_epi64(acc) as u64,
        )
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn ak_mask_andn_del_avx512(dst: *mut u64, del: *const u64, n: u16) -> u16 {
    // SAFETY: AVX-512 enabled.
    unsafe { mask_op_avx512(dst, dst, del, core::ptr::null(), n, true) }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn ak_mask_and_avx512(
    dst: *mut u64,
    a: *const u64,
    b: *const u64,
    n: u16,
) -> u16 {
    // SAFETY: AVX-512 enabled.
    unsafe { mask_op_avx512(dst, a, b, core::ptr::null(), n, false) }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn ak_mask_to_sel16_avx512(sel: *mut u16, mask: *const u64, n: u16) -> u16 {
    if n == 0 {
        return 0;
    }
    // SAFETY: AVX-512 enabled; caller allocates `n + SIFT_SEL_SLACK`.
    unsafe {
        mask_to_sel16_avx512(
            slice::from_raw_parts_mut(sel, (n as usize) + 8),
            slice::from_raw_parts(mask, ak_nw(n)),
            n,
        )
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn ak_key_present_apply_avx512(
    dst: *mut u64,
    kp: *const u64,
    doc_valid: *const u64,
    n: u16,
    negate: bool,
) -> u16 {
    // SAFETY: AVX-512 enabled.
    unsafe {
        if negate {
            mask_op_avx512(dst, dst, kp, doc_valid, n, true)
        } else {
            mask_op_avx512(dst, dst, kp, core::ptr::null(), n, false)
        }
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn ak_cmp_i32_avx512(out: *mut u64, v: *const i32, n: u16, op: u32, c: i32) {
    if n == 0 {
        return;
    }
    // SAFETY: AVX-512 enabled.
    unsafe {
        cmp_i32_avx512(
            slice::from_raw_parts_mut(out, ak_nw(n)),
            slice::from_raw_parts(v, n as usize),
            cmp_op_of(op),
            c,
        );
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn ak_cmp_i64_avx512(out: *mut u64, v: *const i64, n: u16, op: u32, c: i64) {
    if n == 0 {
        return;
    }
    // SAFETY: AVX-512 enabled.
    unsafe {
        cmp_i64_avx512(
            slice::from_raw_parts_mut(out, ak_nw(n)),
            slice::from_raw_parts(v, n as usize),
            cmp_op_of(op),
            c,
        );
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn ak_cmp_f64_avx512(out: *mut u64, v: *const f64, n: u16, op: u32, c: f64) {
    if n == 0 {
        return;
    }
    // SAFETY: AVX-512 enabled.
    unsafe {
        cmp_f64_avx512(
            slice::from_raw_parts_mut(out, ak_nw(n)),
            slice::from_raw_parts(v, n as usize),
            cmp_op_of(op),
            c,
        );
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn ak_in_set_i64_avx512(
    out: *mut u64,
    v: *const i64,
    n: u16,
    set: *const i64,
    nset: u8,
) {
    // SAFETY: AVX-512 enabled.
    unsafe { call_in_set(out, v, n, set, nset, |o, v, s| in_set_i64_avx512(o, v, s)) };
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn ak_hash_i64_avx512(
    h: *mut u64,
    v: *const i64,
    sel: *const u16,
    n: u16,
    mix: bool,
) {
    // SAFETY: AVX-512 enabled.
    unsafe { call_hash_i64_sel(h, v, sel, n, mix, |h, v, s, m| hash_i64_avx512(h, v, s, m)) };
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn ak_sum_i64_to_i128_avx512(
    v: *const i64,
    mask: *const u64,
    n: u16,
    init: SiftI128,
) -> SiftI128 {
    // SAFETY: AVX-512 enabled.
    unsafe { call_sum_i64(v, mask, n, init, |v, m| sum_i64_avx512(v, m)) }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn ak_sum_i64_checked_avx512(
    v: *const i64,
    mask: *const u64,
    n: u16,
    out: *mut i64,
) -> bool {
    // SAFETY: AVX-512 enabled.
    let s = unsafe { ak_sum_i64_to_i128_avx512(v, mask, n, SiftI128::default()) };
    if s.hi != ((s.lo as i64) >> 63) {
        return false;
    }
    // SAFETY: `out` is writable.
    unsafe { *out = s.lo as i64 };
    true
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn ak_sum_f64_fast_avx512(
    v: *const f64,
    mask: *const u64,
    n: u16,
    init: f64,
) -> f64 {
    // SAFETY: AVX-512 enabled.
    unsafe { call_sum_f64(v, mask, n, init, |v, m, i| sum_f64_avx512(v, m, i)) }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn ak_minmax_i64_avx512(
    mn: *mut i64,
    mx: *mut i64,
    v: *const i64,
    mask: *const u64,
    n: u16,
) -> bool {
    // SAFETY: AVX-512 enabled.
    unsafe { call_minmax(mn, mx, v, mask, n, |v, m| minmax_i64_avx512(v, m)) }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn ak_lin_i64_avx512(
    dst: *mut i64,
    a: *const i64,
    ka: i32,
    b: *const i64,
    kb: i32,
    n: u16,
) {
    let vka = _mm512_set1_epi64(i64::from(ka));
    let vkb = _mm512_set1_epi64(i64::from(kb));
    let len = n as usize;
    let mut i = 0usize;
    // SAFETY: AVX-512 DQ enabled.
    unsafe {
        while i + 8 <= len {
            let va = _mm512_mullo_epi64(_mm512_loadu_si512(a.add(i).cast()), vka);
            let vb = _mm512_mullo_epi64(_mm512_loadu_si512(b.add(i).cast()), vkb);
            _mm512_storeu_si512(dst.add(i).cast(), _mm512_add_epi64(va, vb));
            i += 8;
        }
        while i < len {
            let av = (*a.add(i) as u64).wrapping_mul(i64::from(ka) as u64);
            let bv = (*b.add(i) as u64).wrapping_mul(i64::from(kb) as u64);
            *dst.add(i) = av.wrapping_add(bv) as i64;
            i += 1;
        }
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn ak_mulw_i64_avx512(dst: *mut i64, a: *const i64, b: *const i64, n: u16) {
    let len = n as usize;
    let mut i = 0usize;
    // SAFETY: AVX-512 DQ enabled.
    unsafe {
        while i + 8 <= len {
            let va = _mm512_loadu_si512(a.add(i).cast());
            let vb = _mm512_loadu_si512(b.add(i).cast());
            _mm512_storeu_si512(dst.add(i).cast(), _mm512_mullo_epi64(va, vb));
            i += 8;
        }
        while i < len {
            *dst.add(i) = (*a.add(i) as u64).wrapping_mul(*b.add(i) as u64) as i64;
            i += 1;
        }
    }
}

macro_rules! def_conflict_slot {
    ($name:ident, $inner:path, ($($arg:ident : $ty:ty),*)) => {
        #[inline(never)]
        #[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
        unsafe extern "C" fn $name($($arg: $ty),*) {
            // SAFETY: forwards validated arguments.
            unsafe { $inner($($arg),*) };
        }
    };
}

def_conflict_slot!(count_gid_conflict_avx512, ak_count_gid_sc, (cnt: *mut i64, gid: *const u32, sel: *const u16, n: u16));
def_conflict_slot!(sum_gid_i32_conflict_avx512, ak_sum_gid_i32_sc, (acc: *mut i64, gid: *const u32, v: *const i32, sel: *const u16, n: u16));
def_conflict_slot!(sum_gid_i64_conflict_avx512, ak_sum_gid_i64_sc, (acc: *mut i64, gid: *const u32, v: *const i64, sel: *const u16, n: u16));
def_conflict_slot!(sum_gid_i64_to_i128_conflict_avx512, ak_sum_gid_i64_to_i128_sc, (acc: *mut SiftI128, gid: *const u32, v: *const i64, sel: *const u16, n: u16));
def_conflict_slot!(sum_gid_i128_conflict_avx512, ak_sum_gid_i128_sc, (acc: *mut SiftI128, gid: *const u32, v: *const SiftI128, sel: *const u16, n: u16));
def_conflict_slot!(sum_gid_f64_fast_conflict_avx512, ak_sum_gid_f64_fast_sc, (acc: *mut f64, gid: *const u32, v: *const f64, sel: *const u16, n: u16));
def_conflict_slot!(minmax_gid_i64_conflict_avx512, ak_minmax_gid_i64_sc, (mn: *mut i64, mx: *mut i64, gid: *const u32, v: *const i64, sel: *const u16, n: u16));
def_conflict_slot!(minmax_gid_f64_conflict_avx512, ak_minmax_gid_f64_sc, (mn: *mut f64, mx: *mut f64, gid: *const u32, v: *const f64, sel: *const u16, n: u16));

def_sbbf_slots!(
    sbbf_avx512,
    sift_abi::SIFT_SIMD_AVX512,
    super::ak_mask_and_avx512,
    super::ak_cmp_i64_avx512,
    super::ak_hash_i64_avx512
);

pub(crate) const AGG_TABLE_AVX512: SiftAggKernels = SiftAggKernels {
    mask_andn_del: ak_mask_andn_del_avx512,
    mask_and: ak_mask_and_avx512,
    mask_to_sel16: ak_mask_to_sel16_avx512,
    key_present_apply: ak_key_present_apply_avx512,
    cmp_i32: ak_cmp_i32_avx512,
    cmp_i64: ak_cmp_i64_avx512,
    cmp_f64: ak_cmp_f64_avx512,
    cmp_i128: ak_cmp_i128_sc,
    cmp2_i32: ak_cmp2_i32_sc,
    cmp2_i64: ak_cmp2_i64_sc,
    cmp2_f64: ak_cmp2_f64_sc,
    lut_u32: ak_lut_u32_sc,
    in_set_i64: ak_in_set_i64_avx512,
    cmp_strview_eq: ak_cmp_strview_eq_sc,
    stream_run_ne_i64: ak_stream_run_ne_i64_sc,
    hash_i32: ak_hash_i32_sc,
    hash_i64: ak_hash_i64_avx512,
    hash_i128: ak_hash_i128_sc,
    hash_strview: ak_hash_strview_sc,
    sum_i32: ak_sum_i32_sc,
    sum_i64_checked: ak_sum_i64_checked_avx512,
    sum_i64_to_i128: ak_sum_i64_to_i128_avx512,
    sum_i128: ak_sum_i128_sc,
    sum_f64_fast: ak_sum_f64_fast_avx512,
    minmax_i32: ak_minmax_i32_sc,
    minmax_i64: ak_minmax_i64_avx512,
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
    lin_i64: ak_lin_i64_avx512,
    mulw_i64: ak_mulw_i64_avx512,
    mask_and_gran: sbbf_avx512::mask_and_gran,
    dict_pair_gid: ak_dict_pair_gid_sc,
    sbbf_probe_any: sbbf_avx512::sbbf_probe_any,
    sbbf_probe_all: sbbf_avx512::sbbf_probe_all,
    sbbf_probe_vec_hash: sbbf_avx512::sbbf_probe_vec_hash,
    sbbf_probe_vec_i64: sbbf_avx512::sbbf_probe_vec_i64,
};

pub(crate) const AGG_TABLE_AVX512_CONFLICT: SiftAggKernels = SiftAggKernels {
    count_gid: count_gid_conflict_avx512,
    sum_gid_i32: sum_gid_i32_conflict_avx512,
    sum_gid_i64: sum_gid_i64_conflict_avx512,
    sum_gid_i64_to_i128: sum_gid_i64_to_i128_conflict_avx512,
    sum_gid_i128: sum_gid_i128_conflict_avx512,
    sum_gid_f64_fast: sum_gid_f64_fast_conflict_avx512,
    minmax_gid_i64: minmax_gid_i64_conflict_avx512,
    minmax_gid_f64: minmax_gid_f64_conflict_avx512,
    ..AGG_TABLE_AVX512
};
