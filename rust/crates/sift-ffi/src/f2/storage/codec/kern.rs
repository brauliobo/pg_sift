//! C-ABI FFI exports for `src/col/codec/kern.c` scalar tables, decimal power
//! tables, SIMD kernel dispatch (`sift_cck`, `sift_cc_kernels_for`,
//! `sift_cc_kernels_init`), and `sift_cc_set_ones`.

use crate::core_runtime::cpu_api::sift_cpu_register;
use core::ffi::c_void;
use core::sync::atomic::{AtomicPtr, Ordering};
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
use sift_abi::SIFT_SIMD_NEON;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
use sift_abi::{SIFT_SIMD_AVX2, SIFT_SIMD_AVX512};

use sift_codec::{P10_F4, P10_F8};

use crate::simd_ffi::codec_kern::{
    SiftCcKernels, cc_alp_f4_sc, cc_alp_f8_sc, cc_alp_keys_f4_sc, cc_alp_keys_f8_sc,
    cc_alprd_decode_f8_sc, cc_bss_decode_f8_sc, cc_bss_encode_f8_sc, cc_bytes_to_bits_sc,
    cc_count_nonzero_u8_sc, cc_delta_u32_sc, cc_f8_from_keys_sc, cc_for_i64_u8_sc,
    cc_for_i64_u16_sc, cc_for_i64_u32_sc, cc_for_i64_u64_sc, cc_for_sel_u8_sc, cc_for_sel_u16_sc,
    cc_for_sel_u32_sc, cc_for_sel_u64_sc, cc_gather_u32_sc, cc_i64_stats_delta_sc, cc_max32_sc,
    cc_pack32_sc, cc_prefix32_sc, cc_prefix64_sc, cc_range_u8_sc, cc_range_u16_sc, cc_range_u32_sc,
    cc_range_u64_sc, cc_rle_expand32_sc, cc_scale32_sc, cc_scale64_sc, cc_sub_base_u32_sc,
    cc_unpack_range32_sc, cc_unpack32_sc, sift_cc_kernels_avx2, sift_cc_kernels_avx512,
    sift_cc_kernels_neon,
};

/// C-ABI mirror of `SiftCpu` in `src/core/cpu.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCpu {
    pub flags: u32,
    pub detected: i32,
    pub active: i32,
}

unsafe extern "C" {
    static sift_cpu: CSiftCpu;
}

#[unsafe(no_mangle)]
pub static sift_cc_p10: [f64; 19] = P10_F8;

#[unsafe(no_mangle)]
pub static sift_cc_p10f: [f32; 11] = P10_F4;

/// Exported scalar kernel table (`sift_cc_kernels_scalar`).
#[unsafe(no_mangle)]
pub static sift_cc_kernels_scalar: SiftCcKernels = SiftCcKernels {
    unpack32: cc_unpack32_sc,
    pack32: cc_pack32_sc,
    i64_stats_delta: cc_i64_stats_delta_sc,
    sub_base_u32: cc_sub_base_u32_sc,
    delta_u32: cc_delta_u32_sc,
    unpack_range32: cc_unpack_range32_sc,
    prefix32: cc_prefix32_sc,
    prefix64: cc_prefix64_sc,
    max32: cc_max32_sc,
    alp_keys_f8: cc_alp_keys_f8_sc,
    alp_keys_f4: cc_alp_keys_f4_sc,
    rle_expand32: cc_rle_expand32_sc,
    scale32: cc_scale32_sc,
    scale64: cc_scale64_sc,
    alp_f8: cc_alp_f8_sc,
    alp_f4: cc_alp_f4_sc,
    range: [
        cc_range_u8_sc,
        cc_range_u16_sc,
        cc_range_u32_sc,
        cc_range_u64_sc,
    ],
    for_i64: [
        cc_for_i64_u8_sc,
        cc_for_i64_u16_sc,
        cc_for_i64_u32_sc,
        cc_for_i64_u64_sc,
    ],
    for_i64_sel: [
        cc_for_sel_u8_sc,
        cc_for_sel_u16_sc,
        cc_for_sel_u32_sc,
        cc_for_sel_u64_sc,
    ],
    gather_u32: cc_gather_u32_sc,
    f8_from_keys: cc_f8_from_keys_sc,
    bss_decode_f8: cc_bss_decode_f8_sc,
    bss_encode_f8: cc_bss_encode_f8_sc,
    bytes_to_bits: cc_bytes_to_bits_sc,
    count_nonzero_u8: cc_count_nonzero_u8_sc,
    alprd_decode_f8: cc_alprd_decode_f8_sc,
};

/// Active codec kernel dispatch pointer (`sift_cck`), updated on `sift.simd` rebind.
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static sift_cck: AtomicPtr<SiftCcKernels> =
    AtomicPtr::new((&raw const sift_cc_kernels_scalar).cast_mut());

/// Selects the codec kernel table for `level`, capped at `sift_cpu.detected`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_cc_kernels_for(level: i32) -> *const SiftCcKernels {
    // SAFETY: `sift_cpu` is initialized by `sift_cpu_init` and read-only afterward.
    let detected = unsafe { sift_cpu.detected };
    #[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
    {
        if level >= SIFT_SIMD_NEON as i32 && detected >= SIFT_SIMD_NEON as i32 {
            return &raw const sift_cc_kernels_neon;
        }
    }
    #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
    {
        let level = level.min(detected);
        if level == SIFT_SIMD_AVX512 as i32 {
            return &raw const sift_cc_kernels_avx512;
        }
        if level == SIFT_SIMD_AVX2 as i32 {
            return &raw const sift_cc_kernels_avx2;
        }
    }
    let _ = (level, detected);
    let _ = (
        &raw const sift_cc_kernels_avx2,
        &raw const sift_cc_kernels_avx512,
        &raw const sift_cc_kernels_neon,
    );
    &raw const sift_cc_kernels_scalar
}

unsafe extern "C" fn cc_rebind(cpu: *const crate::core_runtime::cpu_api::CSiftCpu) {
    if cpu.is_null() {
        return;
    }
    // SAFETY: `cpu` is valid for the duration of the rebind callback.
    let active = unsafe { (*cpu).active };
    sift_cck.store(sift_cc_kernels_for(active).cast_mut(), Ordering::Release);
}

/// Registers codec kernel SIMD rebind callback with `sift_cpu_register`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_cc_kernels_init() {
    // SAFETY: `sift_cpu_register` accepts a valid C callback pointer and invokes it immediately.
    unsafe {
        sift_cpu_register(cc_rebind);
    }
}

macro_rules! export_scalar_range {
    ($name:ident, $inner:ident) => {
        /// # Safety
        /// Forwarded directly to the validated scalar range kernel.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(
            a: *const c_void,
            n: u32,
            lo: u64,
            span: u64,
            bits: *mut u64,
        ) {
            // SAFETY: forwarded to identical-signature scalar kernel.
            unsafe { $inner(a, n, lo, span, bits) }
        }
    };
}

macro_rules! export_scalar_for_i64 {
    ($name:ident, $inner:ident) => {
        /// # Safety
        /// Forwarded directly to the validated scalar FOR-i64 kernel.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(a: *const c_void, n: u32, base: i64, dst: *mut i64) {
            // SAFETY: forwarded to identical-signature scalar kernel.
            unsafe { $inner(a, n, base, dst) }
        }
    };
}

macro_rules! export_scalar_for_sel {
    ($name:ident, $inner:ident) => {
        /// # Safety
        /// Forwarded directly to the validated scalar FOR-sel kernel.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(
            a: *const c_void,
            idx: *const u32,
            n: u32,
            base: i64,
            dst: *mut i64,
        ) {
            // SAFETY: forwarded to identical-signature scalar kernel.
            unsafe { $inner(a, idx, n, base, dst) }
        }
    };
}

export_scalar_range!(sift_cc_range_u8_scalar, cc_range_u8_sc);
export_scalar_range!(sift_cc_range_u16_scalar, cc_range_u16_sc);
export_scalar_range!(sift_cc_range_u32_scalar, cc_range_u32_sc);
export_scalar_range!(sift_cc_range_u64_scalar, cc_range_u64_sc);

export_scalar_for_i64!(sift_cc_for_i64_u8_scalar, cc_for_i64_u8_sc);
export_scalar_for_i64!(sift_cc_for_i64_u16_scalar, cc_for_i64_u16_sc);
export_scalar_for_i64!(sift_cc_for_i64_u32_scalar, cc_for_i64_u32_sc);
export_scalar_for_i64!(sift_cc_for_i64_u64_scalar, cc_for_i64_u64_sc);

export_scalar_for_sel!(sift_cc_for_sel_u8_scalar, cc_for_sel_u8_sc);
export_scalar_for_sel!(sift_cc_for_sel_u16_scalar, cc_for_sel_u16_sc);
export_scalar_for_sel!(sift_cc_for_sel_u32_scalar, cc_for_sel_u32_sc);
export_scalar_for_sel!(sift_cc_for_sel_u64_scalar, cc_for_sel_u64_sc);
