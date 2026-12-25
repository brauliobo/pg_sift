//! C-ABI FFI exports for `src/col/shred/kern.c` scalar kernel table and
//! runtime SIMD dispatch (`sift_shred_kernels_scalar`, `sift_shred_kern`,
//! `sift_shred_kernels_for`, `sift_shred_init`).

use crate::core_runtime::cpu_api::sift_cpu_register;
use core::ptr;
use core::slice;
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
use sift_abi::SIFT_SIMD_NEON;
#[cfg(target_arch = "x86_64")]
use sift_abi::{SIFT_SIMD_AVX2, SIFT_SIMD_AVX512};

use crate::flip3_f2_storage::codec_kern_ffi::CSiftCpu;
use crate::simd_ffi::shred_kern::{
    SiftShredKernels, sift_shred_kernels_avx2, sift_shred_kernels_avx512, sift_shred_kernels_neon,
};

unsafe extern "C" {
    static sift_cpu: CSiftCpu;
}

unsafe extern "C" fn state_counts_scalar(state: *const u8, n: u32, counts: *mut u32) {
    let mut c = [0u32; 4];
    if n > 0 && !state.is_null() {
        // SAFETY: caller guarantees `state` holds `n` bytes in `0..=3`.
        let s = unsafe { slice::from_raw_parts(state, n as usize) };
        for &b in s {
            c[usize::from(b & 3)] += 1;
        }
    }
    if !counts.is_null() {
        // SAFETY: caller guarantees `counts` holds 4 writable u32s.
        unsafe { slice::from_raw_parts_mut(counts, 4) }.copy_from_slice(&c);
    }
}

unsafe extern "C" fn state_bits_scalar(state: *const u8, n: u32, nulls: *mut u64, ovf: *mut u64) {
    if n == 0 || state.is_null() || nulls.is_null() || ovf.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid buffers for `n` rows.
    unsafe { crate::simd_ffi::shred_kern::state_bits_sc(state, n, nulls, ovf) };
}

unsafe extern "C" fn minmax_i64_scalar(
    state: *const u8,
    val: *const i64,
    n: u32,
    min: *mut i64,
    max: *mut i64,
) -> bool {
    if n == 0 || state.is_null() || val.is_null() || min.is_null() || max.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid buffers for `n` rows and writable `min`/`max`.
    unsafe { crate::simd_ffi::shred_kern::minmax_sc(state, val, n, 0i64, min, max) }
}

unsafe extern "C" fn minmax_f64_scalar(
    state: *const u8,
    val: *const f64,
    n: u32,
    min: *mut f64,
    max: *mut f64,
) -> bool {
    if n == 0 || state.is_null() || val.is_null() || min.is_null() || max.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid buffers for `n` rows and writable `min`/`max`.
    unsafe { crate::simd_ffi::shred_kern::minmax_sc(state, val, n, 0.0f64, min, max) }
}

#[unsafe(no_mangle)]
pub static sift_shred_kernels_scalar: SiftShredKernels = SiftShredKernels {
    state_counts: state_counts_scalar,
    state_bits: state_bits_scalar,
    minmax_i64: minmax_i64_scalar,
    minmax_f64: minmax_f64_scalar,
};

#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static sift_shred_kern: AtomicPtr<SiftShredKernels> =
    AtomicPtr::new((&raw const sift_shred_kernels_scalar).cast_mut());

#[unsafe(no_mangle)]
pub extern "C" fn sift_shred_kernels_for(level: i32) -> *const SiftShredKernels {
    // SAFETY: `sift_cpu` is initialized at startup and read-only afterward.
    let detected = unsafe { sift_cpu.detected };
    if level > detected {
        return ptr::null();
    }
    #[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
    {
        if level == SIFT_SIMD_NEON as i32 {
            return &raw const sift_shred_kernels_neon;
        }
    }
    #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
    {
        if level == SIFT_SIMD_AVX512 as i32 {
            return &raw const sift_shred_kernels_avx512;
        }
        if level == SIFT_SIMD_AVX2 as i32 {
            return &raw const sift_shred_kernels_avx2;
        }
    }
    let _ = (
        level,
        SIFT_SIMD_AVX2,
        SIFT_SIMD_AVX512,
        &raw const sift_shred_kernels_avx2,
        &raw const sift_shred_kernels_avx512,
        &raw const sift_shred_kernels_neon,
    );
    &raw const sift_shred_kernels_scalar
}

unsafe extern "C" fn shred_rebind(cpu: *const crate::core_runtime::cpu_api::CSiftCpu) {
    if cpu.is_null() {
        return;
    }
    // SAFETY: `cpu` is valid for the duration of the rebind callback.
    let active = unsafe { (*cpu).active };
    sift_shred_kern.store(sift_shred_kernels_for(active).cast_mut(), Ordering::Release);
}

static SHRED_INIT_DONE: AtomicBool = AtomicBool::new(false);

/// Idempotently registers the shredder SIMD rebind callback with `sift_cpu_register`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_shred_init() {
    if !SHRED_INIT_DONE.swap(true, Ordering::AcqRel) {
        // SAFETY: `sift_cpu_register` accepts a valid C callback pointer.
        unsafe {
            sift_cpu_register(shred_rebind);
        }
    }
}
