//! C-ABI FFI exports for Format 1 scalar column kernels and SIMD dispatch
//! (`src/core/simd_kern.h`, `src/core/simd_kern_int.h`), replacing `src/col/f1/kern/kern.c`.

use core::ffi::c_int;
use core::sync::atomic::{AtomicPtr, Ordering};
use sift_abi::SIFT_SIMD_AVX2;
use sift_abi::SIFT_SIMD_AVX512;
use sift_abi::SIFT_SIMD_NEON;

use crate::simd_ffi::col_kern::{
    SiftColKernels, sift_col_kernels_avx2, sift_col_kernels_avx512, sift_col_kernels_neon,
};

use crate::core_runtime::cpu_api::{CSiftCpu, sift_cpu, sift_cpu_register};

/// C-ABI mirror of `SiftCpu` in `src/core/cpu.h` (aliased to shared `CSiftCpu`).
pub type SiftCpuC = CSiftCpu;

/// Exported scalar `SiftColKernels` table (`sift_col_kernels_scalar`).
#[unsafe(no_mangle)]
pub static sift_col_kernels_scalar: SiftColKernels = crate::simd_ffi::col_kern::COLK_SCALAR_TABLE;

/// Active global column-kernel dispatch table pointer (`sift_colk`).
///
/// Backed by an `AtomicPtr` (identical 8-byte C pointer ABI in `.data`) so no
/// Rust-owned `static mut` exists; `extern "C"` re-exposes the symbol as
/// `*const SiftColKernels` for in-crate readers.
#[unsafe(export_name = "sift_colk")]
pub static SIFT_COLK_STORAGE: AtomicPtr<SiftColKernels> =
    AtomicPtr::new((&raw const sift_col_kernels_scalar).cast_mut());

unsafe extern "C" {
    pub static sift_colk: *const SiftColKernels;
}

/// Returns the `SiftColKernels` dispatch table for `level` capped by `sift_cpu.detected`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_col_kernels_for(level: c_int) -> *const SiftColKernels {
    let det = sift_cpu.detected.load(Ordering::Relaxed);
    let eff = (level.max(0) as u32).min(det.max(0) as u32);
    crate::guard::select_simd_table(
        eff,
        SIFT_SIMD_AVX2,
        SIFT_SIMD_AVX512,
        SIFT_SIMD_NEON,
        &raw const sift_col_kernels_scalar,
        &raw const sift_col_kernels_avx2,
        &raw const sift_col_kernels_avx512,
        &raw const sift_col_kernels_neon,
    )
}

unsafe extern "C" fn col_kernels_rebind(cpu: *const SiftCpuC) {
    if !cpu.is_null() {
        // SAFETY: `cpu` is valid for the duration of the rebind callback.
        let active = unsafe { (*cpu).active };
        SIFT_COLK_STORAGE.store(sift_col_kernels_for(active).cast_mut(), Ordering::Release);
    }
}

/// Registers the column-kernel rebind callback with `sift_cpu` (`sift_col_kernels_init`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_col_kernels_init() {
    // SAFETY: registers valid C-ABI callback with `sift_cpu_register`.
    unsafe { sift_cpu_register(col_kernels_rebind) };
}
