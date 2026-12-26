//! AArch64 NEON column chunk codec kernels replacing `src/col/codec/neon.c`.

#![cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]

use core::ffi::c_void;
use core::slice;

use sift_simd::bits::{bytes_to_bits_neon, count_nonzero_u8_neon};
use sift_simd::codec::{
    alp_f8_from_keys_neon, for_i64_u32_neon, for_i64_u64_neon, max32_neon, range_u8_neon,
};

use super::codec_kern::{
    SiftCcKernels, cc_alp_f4_sc, cc_alp_f8_sc, cc_alp_keys_f4_sc, cc_alp_keys_f8_sc,
    cc_alprd_decode_f8_sc, cc_bss_decode_f8_sc, cc_bss_encode_f8_sc, cc_delta_u32_sc,
    cc_for_i64_u8_sc, cc_for_i64_u16_sc, cc_for_sel_u8_sc, cc_for_sel_u16_sc, cc_for_sel_u32_sc,
    cc_for_sel_u64_sc, cc_gather_u32_sc, cc_i64_stats_delta_sc, cc_pack32_sc, cc_prefix32_sc,
    cc_prefix64_sc, cc_range_u16_sc, cc_range_u32_sc, cc_range_u64_sc, cc_rle_expand32_sc,
    cc_scale32_sc, cc_scale64_sc, cc_sub_base_u32_sc, cc_unpack_range32_sc, cc_unpack32_sc,
    zero_pad_bits,
};

#[inline(never)]
unsafe extern "C" fn cc_max32_neon(a: *const u32, n: u32) -> u32 {
    if n == 0 {
        return 0;
    }
    // SAFETY: NEON baseline; `a` holds `n` u32s.
    unsafe { max32_neon(slice::from_raw_parts(a, n as usize)) }
}

#[inline(never)]
pub(crate) unsafe extern "C" fn cc_range_u8_neon(
    a: *const c_void,
    n: u32,
    lo: u64,
    span: u64,
    bits: *mut u64,
) {
    // SAFETY: NEON baseline.
    unsafe {
        super::codec_kern::call_range_u::<u8>(a, n, bits, |s, b| {
            range_u8_neon(s, lo as u8, span as u8, b)
        })
    };
}

#[inline(never)]
pub(crate) unsafe extern "C" fn cc_for_i64_u32_neon(
    a: *const c_void,
    n: u32,
    base: i64,
    dst: *mut i64,
) {
    if n == 0 {
        return;
    }
    // SAFETY: NEON baseline.
    unsafe {
        for_i64_u32_neon(
            slice::from_raw_parts(a.cast::<u32>(), n as usize),
            base,
            slice::from_raw_parts_mut(dst, n as usize),
        );
    }
}

#[inline(never)]
pub(crate) unsafe extern "C" fn cc_for_i64_u64_neon(
    a: *const c_void,
    n: u32,
    base: i64,
    dst: *mut i64,
) {
    if n == 0 {
        return;
    }
    // SAFETY: NEON baseline.
    unsafe {
        for_i64_u64_neon(
            slice::from_raw_parts(a.cast::<u64>(), n as usize),
            base,
            slice::from_raw_parts_mut(dst, n as usize),
        );
    }
}

#[inline(never)]
pub(crate) unsafe extern "C" fn cc_f8_from_keys_neon(a: *mut i64, n: u32) {
    if n == 0 {
        return;
    }
    // SAFETY: NEON baseline.
    unsafe { alp_f8_from_keys_neon(slice::from_raw_parts_mut(a, n as usize)) };
}

#[inline(never)]
unsafe extern "C" fn cc_bytes_to_bits_neon(flags: *const u8, n: u32, invert: bool, out: *mut u8) {
    if n == 0 {
        return;
    }
    // SAFETY: NEON baseline.
    unsafe {
        bytes_to_bits_neon(
            slice::from_raw_parts(flags, n as usize),
            invert,
            slice::from_raw_parts_mut(out, (n as usize).div_ceil(8)),
        );
    }
}

#[inline(never)]
unsafe extern "C" fn cc_count_nonzero_u8_neon(a: *const u8, n: u32) -> u32 {
    if n == 0 {
        return 0;
    }
    // SAFETY: NEON baseline.
    unsafe { count_nonzero_u8_neon(slice::from_raw_parts(a, n as usize)) }
}

pub(crate) const CODEC_TABLE_NEON: SiftCcKernels = SiftCcKernels {
    unpack32: cc_unpack32_sc,
    pack32: cc_pack32_sc,
    i64_stats_delta: cc_i64_stats_delta_sc,
    sub_base_u32: cc_sub_base_u32_sc,
    delta_u32: cc_delta_u32_sc,
    unpack_range32: cc_unpack_range32_sc,
    prefix32: cc_prefix32_sc,
    prefix64: cc_prefix64_sc,
    max32: cc_max32_neon,
    alp_keys_f8: cc_alp_keys_f8_sc,
    alp_keys_f4: cc_alp_keys_f4_sc,
    rle_expand32: cc_rle_expand32_sc,
    scale32: cc_scale32_sc,
    scale64: cc_scale64_sc,
    alp_f8: cc_alp_f8_sc,
    alp_f4: cc_alp_f4_sc,
    range: [
        cc_range_u8_neon,
        cc_range_u16_sc,
        cc_range_u32_sc,
        cc_range_u64_sc,
    ],
    for_i64: [
        cc_for_i64_u8_sc,
        cc_for_i64_u16_sc,
        cc_for_i64_u32_neon,
        cc_for_i64_u64_neon,
    ],
    for_i64_sel: [
        cc_for_sel_u8_sc,
        cc_for_sel_u16_sc,
        cc_for_sel_u32_sc,
        cc_for_sel_u64_sc,
    ],
    gather_u32: cc_gather_u32_sc,
    f8_from_keys: cc_f8_from_keys_neon,
    bss_decode_f8: cc_bss_decode_f8_sc,
    bss_encode_f8: cc_bss_encode_f8_sc,
    bytes_to_bits: cc_bytes_to_bits_neon,
    count_nonzero_u8: cc_count_nonzero_u8_neon,
    alprd_decode_f8: cc_alprd_decode_f8_sc,
};
