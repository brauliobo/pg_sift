//! Runtime CPU feature detection and SIMD dispatch registry
//! (replaces `src/core/cpu.c` across PG, SQLite, and MariaDB).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicI32, AtomicPtr, AtomicU32, Ordering};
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

use super::spool_ffi::{
    sift_rs_cpu_level_from_flags, sift_rs_cpu_level_name, sift_rs_cpu_parse_level,
    sift_rs_cpu_pdep_slow,
};

const SIFT_MAX_REBINDS: usize = 32;

#[cfg(target_arch = "aarch64")]
const HAVE_NEON_BOOL: bool = true;
#[cfg(target_arch = "aarch64")]
const SIFT_SIMD_TOP_C: c_int = 1;

#[cfg(not(target_arch = "aarch64"))]
const HAVE_NEON_BOOL: bool = false;
#[cfg(not(target_arch = "aarch64"))]
const SIFT_SIMD_TOP_C: c_int = 2;

const SIFT_SIMD_AUTO: c_int = SIFT_SIMD_TOP_C + 1;

/// C-ABI mirror of `SiftCpu` in `src/core/cpu.h` (12 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCpu {
    pub flags: u32,
    pub detected: c_int,
    pub active: c_int,
}

/// Atomic-backed static storage matching `SiftCpu` ABI layout (12 bytes, zero `static mut`).
#[repr(C)]
#[derive(Debug)]
pub struct CAtomicSiftCpu {
    pub flags: AtomicU32,
    pub detected: AtomicI32,
    pub active: AtomicI32,
}

const _: () = assert!(core::mem::size_of::<CAtomicSiftCpu>() == core::mem::size_of::<CSiftCpu>());

/// Global runtime CPU capability state (`extern PGDLLIMPORT SiftCpu sift_cpu;`).
#[unsafe(no_mangle)]
pub static sift_cpu: CAtomicSiftCpu = CAtomicSiftCpu {
    flags: AtomicU32::new(0),
    detected: AtomicI32::new(0),
    active: AtomicI32::new(0),
};

static REBINDS: [AtomicPtr<c_void>; SIFT_MAX_REBINDS] =
    [const { AtomicPtr::new(ptr::null_mut()) }; SIFT_MAX_REBINDS];
static NREBINDS: AtomicI32 = AtomicI32::new(0);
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

#[inline]
fn cpu_ptr() -> *const CSiftCpu {
    (&raw const sift_cpu).cast::<CSiftCpu>()
}

#[inline]
unsafe fn invoke_rebind(raw: *mut c_void) {
    if raw.is_null() {
        return;
    }
    let fn_ptr: unsafe extern "C" fn(*const CSiftCpu) =
        // SAFETY: only non-null `SiftDispatchRebind` pointers are stored in `REBINDS`.
        unsafe { *(&raw const raw).cast::<unsafe extern "C" fn(*const CSiftCpu)>() };
    // SAFETY: `cpu_ptr()` points to static `sift_cpu` with matching `CSiftCpu` layout.
    unsafe { fn_ptr(cpu_ptr()) };
}

fn apply_level() {
    let det = sift_cpu.detected.load(Ordering::Relaxed);
    let guc = SIMD_GUC.load(Ordering::Relaxed);
    sift_cpu.active.store(guc.min(det), Ordering::Relaxed);
    let n = (NREBINDS.load(Ordering::Acquire).max(0) as usize).min(SIFT_MAX_REBINDS);
    for slot in &REBINDS[..n] {
        // SAFETY: every slot `< n` holds a valid `SiftDispatchRebind` function pointer.
        unsafe { invoke_rebind(slot.load(Ordering::Acquire)) };
    }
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

/// Returns the architecture-appropriate name for `level` (`sift_simd_level_name`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_simd_level_name(level: c_int) -> *const c_char {
    sift_rs_cpu_level_name(level, HAVE_NEON_BOOL)
}

/// Registers a SIMD dispatch rebind callback and invokes it immediately (`sift_cpu_register`).
///
/// # Safety
/// `fn_cb` must be a valid function pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cpu_register(fn_cb: unsafe extern "C" fn(*const CSiftCpu)) {
    let idx = NREBINDS.load(Ordering::Acquire).max(0) as usize;
    if idx < SIFT_MAX_REBINDS {
        REBINDS[idx].store(fn_cb as *const () as *mut c_void, Ordering::Release);
        NREBINDS.store((idx + 1) as c_int, Ordering::Release);
    }
    // SAFETY: `cpu_ptr()` points to static `sift_cpu`.
    unsafe { fn_cb(cpu_ptr()) };
}
