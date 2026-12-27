//! AArch64 NEON column kernels replacing `src/col/f1/kern/neon.c`.

#![cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]

use core::ffi::{c_char, c_void};
use core::slice;

use sift_simd::bits::{bits_and_count_neon, bits_count_neon, bits_to_flags_neon, bits_to_idx_neon};

use super::codec_kern::{
    cc_for_i64_u8_sc, cc_for_i64_u16_sc, cc_for_sel_u8_sc, cc_for_sel_u16_sc, cc_for_sel_u32_sc,
    cc_for_sel_u64_sc, cc_gather_u32_sc, cc_range_u16_sc, cc_range_u32_sc, cc_range_u64_sc,
};
use super::codec_kern_neon::{
    cc_f8_from_keys_neon, cc_for_i64_u32_neon, cc_for_i64_u64_neon, cc_range_u8_neon,
};
use super::col_kern::{
    SiftColKernels, colk_anc_match_sc, colk_anc_match32_sc, colk_expand_parents_sc,
    colk_gather_stats_sc, colk_int_stats_sc, colk_lut_u8_sc, colk_lut_u16_sc, colk_lut_u32_sc,
    colk_str_contains_sc, colk_unpack_sc, colk_zone_notnull_sc, colk_zone_range_sc,
    colk_zone_set_sc,
};

macro_rules! fwd_neon {
    ($name:ident, $inner:path, ($($arg:ident : $ty:ty),*) -> $ret:ty) => {
        #[inline(never)]
        unsafe extern "C" fn $name($($arg: $ty),*) -> $ret {
            // SAFETY: forwards validated arguments.
            unsafe { $inner($($arg),*) }
        }
    };
    ($name:ident, $inner:path, ($($arg:ident : $ty:ty),*)) => {
        #[inline(never)]
        unsafe extern "C" fn $name($($arg: $ty),*) {
            // SAFETY: forwards validated arguments.
            unsafe { $inner($($arg),*) };
        }
    };
}

fwd_neon!(colk_range_u16_neon, cc_range_u16_sc, (a: *const c_void, n: u32, lo: u64, span: u64, bits: *mut u64));
fwd_neon!(colk_range_u32_neon, cc_range_u32_sc, (a: *const c_void, n: u32, lo: u64, span: u64, bits: *mut u64));
fwd_neon!(colk_range_u64_neon, cc_range_u64_sc, (a: *const c_void, n: u32, lo: u64, span: u64, bits: *mut u64));
fwd_neon!(colk_lut_u8_neon, colk_lut_u8_sc, (a: *const c_void, n: u32, lutbits: *const u64, bits: *mut u64));
fwd_neon!(colk_zone_range_neon, colk_zone_range_sc, (mn: *const i64, mx: *const i64, n: u32, lo: i64, hi: i64, keep: *mut u64));
fwd_neon!(colk_zone_set_neon, colk_zone_set_sc, (set: *const [u64; 4], n: u32, probe: *const u64, keep: *mut u64));
fwd_neon!(colk_zone_notnull_neon, colk_zone_notnull_sc, (nnull: *const u32, nvals: *const u32, n: u32, keep: *mut u64));
fwd_neon!(colk_unpack_neon, colk_unpack_sc, (src: *const u8, bits: u32, n: u32, dst: *mut u32));
fwd_neon!(colk_for_i64_u8_neon, cc_for_i64_u8_sc, (a: *const c_void, n: u32, base: i64, dst: *mut i64));
fwd_neon!(colk_for_i64_u16_neon, cc_for_i64_u16_sc, (a: *const c_void, n: u32, base: i64, dst: *mut i64));
fwd_neon!(colk_for_sel_u8_neon, cc_for_sel_u8_sc, (a: *const c_void, idx: *const u32, n: u32, base: i64, dst: *mut i64));
fwd_neon!(colk_for_sel_u16_neon, cc_for_sel_u16_sc, (a: *const c_void, idx: *const u32, n: u32, base: i64, dst: *mut i64));
fwd_neon!(colk_for_sel_u32_neon, cc_for_sel_u32_sc, (a: *const c_void, idx: *const u32, n: u32, base: i64, dst: *mut i64));
fwd_neon!(colk_for_sel_u64_neon, cc_for_sel_u64_sc, (a: *const c_void, idx: *const u32, n: u32, base: i64, dst: *mut i64));
fwd_neon!(colk_gather_u32_neon, cc_gather_u32_sc, (a: *const u32, idx: *const u32, n: u32, dst: *mut u32));
fwd_neon!(colk_int_stats_neon, colk_int_stats_sc, (a: *const i64, n: u32, mn: *mut i64, mx: *mut i64, sum: *mut i64, sq: *mut u64));
fwd_neon!(colk_gather_stats_neon, colk_gather_stats_sc, (a: *const i64, idx: *const u32, n: u32, sum: *mut i64, mn: *mut i64, mx: *mut i64));
fwd_neon!(colk_expand_parents_neon, colk_expand_parents_sc, (end: *const u32, np: u32, parent: *mut u32));
fwd_neon!(colk_str_contains_neon, colk_str_contains_sc, (out: *mut u64, bytes: *const c_char, off: *const u32, n: u32, needle: *const c_char, m: u32, fold: bool));
fwd_neon!(colk_anc_match_neon, colk_anc_match_sc, (a: *const i64, n: u32, c: u64, xor_mask: u64, bmin: u64, bmax: u64, bits: *mut u64));
fwd_neon!(colk_anc_match32_neon, colk_anc_match32_sc, (a: *const u32, n: u32, base: u32, c: u32, bmin: u32, bmax: u32, bits: *mut u64));

#[inline(never)]
unsafe extern "C" fn colk_bits_and_neon(dst: *mut u64, src: *const u64, nwords: u32) {
    let n = nwords as usize;
    for i in 0..n {
        // SAFETY: `i < n`.
        unsafe { *dst.add(i) &= *src.add(i) };
    }
}

#[inline(never)]
unsafe extern "C" fn colk_bits_or_neon(dst: *mut u64, src: *const u64, nwords: u32) {
    let n = nwords as usize;
    for i in 0..n {
        // SAFETY: `i < n`.
        unsafe { *dst.add(i) |= *src.add(i) };
    }
}

#[inline(never)]
unsafe extern "C" fn colk_bits_andnot_neon(dst: *mut u64, src: *const u64, nwords: u32) {
    let n = nwords as usize;
    for i in 0..n {
        // SAFETY: `i < n`.
        unsafe { *dst.add(i) &= !*src.add(i) };
    }
}

#[inline(never)]
unsafe extern "C" fn colk_bits_count_neon(a: *const u64, nwords: u32) -> u64 {
    if nwords == 0 {
        return 0;
    }
    // SAFETY: NEON baseline.
    unsafe { bits_count_neon(slice::from_raw_parts(a, nwords as usize)) }
}

#[inline(never)]
unsafe extern "C" fn colk_bits_and_count_neon(a: *const u64, b: *const u64, nwords: u32) -> u64 {
    if nwords == 0 {
        return 0;
    }
    // SAFETY: NEON baseline.
    unsafe {
        bits_and_count_neon(
            slice::from_raw_parts(a, nwords as usize),
            slice::from_raw_parts(b, nwords as usize),
        )
    }
}

#[inline(never)]
unsafe extern "C" fn colk_bits_to_idx_neon(
    bits: *const u64,
    nwords: u32,
    base: u32,
    idx: *mut u32,
) -> u32 {
    if nwords == 0 {
        return 0;
    }
    // SAFETY: NEON baseline.
    unsafe {
        bits_to_idx_neon(
            slice::from_raw_parts(bits, nwords as usize),
            base,
            slice::from_raw_parts_mut(idx, (nwords as usize) * 64 + 16),
        ) as u32
    }
}

#[inline(never)]
unsafe extern "C" fn colk_bits_to_flags_neon(bits: *const u64, n: u32, flags: *mut u8) {
    if n == 0 {
        return;
    }
    // SAFETY: NEON baseline.
    unsafe {
        bits_to_flags_neon(
            slice::from_raw_parts(bits, (n as usize).div_ceil(64)),
            n as usize,
            slice::from_raw_parts_mut(flags, (n as usize).div_ceil(64) * 64),
        );
    }
}

pub(crate) const COL_TABLE_NEON: SiftColKernels = SiftColKernels {
    range: [
        cc_range_u8_neon,
        colk_range_u16_neon,
        colk_range_u32_neon,
        colk_range_u64_neon,
    ],
    lut: [colk_lut_u8_neon, colk_lut_u16_sc, colk_lut_u32_sc],
    bits_and: colk_bits_and_neon,
    bits_or: colk_bits_or_neon,
    bits_andnot: colk_bits_andnot_neon,
    bits_count: colk_bits_count_neon,
    bits_and_count: colk_bits_and_count_neon,
    bits_to_idx: colk_bits_to_idx_neon,
    zone_range: colk_zone_range_neon,
    zone_set: colk_zone_set_neon,
    zone_notnull: colk_zone_notnull_neon,
    unpack: colk_unpack_neon,
    for_i64: [
        colk_for_i64_u8_neon,
        colk_for_i64_u16_neon,
        cc_for_i64_u32_neon,
        cc_for_i64_u64_neon,
    ],
    for_i64_sel: [
        colk_for_sel_u8_neon,
        colk_for_sel_u16_neon,
        colk_for_sel_u32_neon,
        colk_for_sel_u64_neon,
    ],
    gather_u32: colk_gather_u32_neon,
    int_stats: colk_int_stats_neon,
    gather_stats: colk_gather_stats_neon,
    f8_from_keys: cc_f8_from_keys_neon,
    bits_to_flags: colk_bits_to_flags_neon,
    expand_parents: colk_expand_parents_neon,
    str_contains: colk_str_contains_neon,
    anc_match: colk_anc_match_neon,
    anc_match32: colk_anc_match32_neon,
};
