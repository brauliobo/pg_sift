use core::ffi::c_int;
use core::sync::atomic::Ordering;
use sift_abi::{SIFT_SIMD_AVX2, SIFT_SIMD_AVX512, SIFT_SIMD_NEON};
pub use sift_pg_agg_exec::shared::externs::sift_colk;
use sift_pg_core::sys::runtime::cpu_api::{CSiftCpu, sift_cpu, sift_cpu_register};
use sift_pg_core::sys::simd::col_kern::{
    SiftColKernels, sift_col_kernels_avx2, sift_col_kernels_avx512, sift_col_kernels_neon,
};
/// C-ABI mirror of `SiftCpu` in `src/core/cpu.h` (aliased to shared `CSiftCpu`).
pub type SiftCpuC = CSiftCpu;
pub use sift_pg_col::colk::{SIFT_COLK_STORAGE, sift_col_kernels_scalar};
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
        let active = unsafe { (*cpu).active };
        SIFT_COLK_STORAGE.store(sift_col_kernels_for(active).cast_mut(), Ordering::Release);
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_col_kernels_init() {
    unsafe { sift_cpu_register(col_kernels_rebind) };
}
