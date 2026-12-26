//! Runtime CPU feature detection and SIMD dispatch registry
//! (replaces `src/core/cpu.c` across PG, SQLite, and MariaDB).

use core::ffi::{c_char, c_int, c_void};
use core::sync::atomic::{AtomicI32, Ordering};
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
use sift_abi::{
    SIFT_CPU_ARM_CRC32, SIFT_CPU_ARM_DOTPROD, SIFT_CPU_ARM_SVE, SIFT_CPU_ARM_SVE2, SIFT_CPU_NEON,
};
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
use sift_abi::{
    SIFT_CPU_AVX2, SIFT_CPU_AVX512, SIFT_CPU_AVX512_VBMI, SIFT_CPU_AVX512_VBMI2,
    SIFT_CPU_AVX512_VPOPCNT, SIFT_CPU_BMI2, SIFT_CPU_BMI2_FAST, SIFT_CPU_POPCNT, SIFT_CPU_SSE42,
    SIFT_CPU_X86_V3, SIFT_CPU_X86_V4,
};

use super::spool::{sift_rs_cpu_level_from_flags, sift_rs_cpu_parse_level, sift_rs_cpu_pdep_slow};

const HAVE_NEON_BOOL: bool = cfg!(target_arch = "aarch64");
pub const SIFT_SIMD_TOP_C: c_int = if cfg!(target_arch = "aarch64") { 1 } else { 2 };

const SIFT_SIMD_AUTO: c_int = SIFT_SIMD_TOP_C + 1;

pub use sift_pg_base::abi::engine::{CAtomicSiftCpu, CSiftCpu};
use sift_pg_base::cpu::run_rebinds;
pub use sift_pg_base::cpu::{sift_cpu, sift_cpu_register, sift_simd_level_name};

static SIMD_GUC: AtomicI32 = AtomicI32::new(SIFT_SIMD_AUTO);

unsafe extern "C" {
    fn sift_host_register_simd_guc(
        var: *mut c_int,
        boot: c_int,
        assign: unsafe extern "C" fn(c_int, *mut c_void),
    );
}

#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
fn detect_flags() -> u32 {
    let mut f = 0u32;
    let pdep_slow = {
        let leaf0 = core::arch::x86_64::__cpuid(0);
        let is_amd = leaf0.ebx == u32::from_le_bytes(*b"Auth")
            && leaf0.edx == u32::from_le_bytes(*b"enti")
            && leaf0.ecx == u32::from_le_bytes(*b"cAMD");
        if is_amd {
            let leaf1 = core::arch::x86_64::__cpuid(1);
            sift_rs_cpu_pdep_slow(leaf1.eax)
        } else {
            false
        }
    };
    if std::arch::is_x86_feature_detected!("popcnt") {
        f |= SIFT_CPU_POPCNT;
    }
    if std::arch::is_x86_feature_detected!("sse4.2") {
        f |= SIFT_CPU_SSE42;
    }
    if std::arch::is_x86_feature_detected!("bmi2") {
        f |= SIFT_CPU_BMI2 | if pdep_slow { 0 } else { SIFT_CPU_BMI2_FAST };
    }
    if std::arch::is_x86_feature_detected!("avx2") {
        f |= SIFT_CPU_AVX2;
    }
    if std::arch::is_x86_feature_detected!("avx512f")
        && std::arch::is_x86_feature_detected!("avx512bw")
        && std::arch::is_x86_feature_detected!("avx512vl")
        && std::arch::is_x86_feature_detected!("avx512dq")
        && std::arch::is_x86_feature_detected!("avx512cd")
    {
        f |= SIFT_CPU_AVX512;
    }
    if std::arch::is_x86_feature_detected!("avx512vpopcntdq") {
        f |= SIFT_CPU_AVX512_VPOPCNT;
    }
    if std::arch::is_x86_feature_detected!("avx512vbmi2") {
        f |= SIFT_CPU_AVX512_VBMI2;
    }
    if std::arch::is_x86_feature_detected!("avx512vbmi") {
        f |= SIFT_CPU_AVX512_VBMI;
    }
    let v3 = std::arch::is_x86_feature_detected!("avx2")
        && std::arch::is_x86_feature_detected!("bmi1")
        && std::arch::is_x86_feature_detected!("bmi2")
        && std::arch::is_x86_feature_detected!("fma")
        && std::arch::is_x86_feature_detected!("popcnt")
        && std::arch::is_x86_feature_detected!("f16c")
        && std::arch::is_x86_feature_detected!("movbe");
    if v3 {
        f |= SIFT_CPU_X86_V3;
    }
    if v3 && (f & SIFT_CPU_AVX512) != 0 {
        f |= SIFT_CPU_X86_V4;
    }
    f
}

#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
fn detect_flags() -> u32 {
    let mut f = SIFT_CPU_NEON;
    if std::arch::is_aarch64_feature_detected!("crc") {
        f |= SIFT_CPU_ARM_CRC32;
    }
    if std::arch::is_aarch64_feature_detected!("dotprod") {
        f |= SIFT_CPU_ARM_DOTPROD;
    }
    if std::arch::is_aarch64_feature_detected!("sve") {
        f |= SIFT_CPU_ARM_SVE;
    }
    if std::arch::is_aarch64_feature_detected!("sve2") {
        f |= SIFT_CPU_ARM_SVE2;
    }
    f
}

#[cfg(any(
    feature = "simd-none",
    not(any(target_arch = "x86_64", target_arch = "aarch64"))
))]
fn detect_flags() -> u32 {
    let _ = sift_rs_cpu_pdep_slow;
    0
}

fn apply_level() {
    let det = sift_cpu.detected.load(Ordering::Relaxed);
    let guc = SIMD_GUC.load(Ordering::Relaxed);
    sift_cpu.active.store(guc.min(det), Ordering::Relaxed);
    run_rebinds();
}

unsafe extern "C" fn simd_assign(newval: c_int, _extra: *mut c_void) {
    SIMD_GUC.store(newval, Ordering::Relaxed);
    apply_level();
}

/// Detects CPU SIMD flags and registers the `sift.simd` host option (`sift_cpu_init`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_cpu_init() {
    let flags = detect_flags();
    sift_cpu.flags.store(flags, Ordering::Relaxed);
    let det = sift_rs_cpu_level_from_flags(flags, HAVE_NEON_BOOL);
    sift_cpu.detected.store(det, Ordering::Relaxed);
    // SAFETY: `SIMD_GUC.as_ptr()` is static `c_int` storage; `simd_assign` is static.
    unsafe { sift_host_register_simd_guc(SIMD_GUC.as_ptr(), SIFT_SIMD_AUTO, simd_assign) };
    apply_level();
}

/// Parses a SIMD level name (`sift_cpu_parse_level`).
///
/// # Safety
/// `name` must be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cpu_parse_level(name: *const c_char) -> c_int {
    // SAFETY: forwards caller contract to `sift_rs_cpu_parse_level`.
    unsafe { sift_rs_cpu_parse_level(name, HAVE_NEON_BOOL) }
}

/// Caps the active SIMD level and runs all registered rebind callbacks (`sift_cpu_set_level`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_cpu_set_level(level: c_int) {
    SIMD_GUC.store(level, Ordering::Relaxed);
    apply_level();
}
