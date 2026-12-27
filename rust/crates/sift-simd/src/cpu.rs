//! Runtime CPU feature detection and SIMD level dispatch.
//!
//! Uses direct `cpuid` / `xgetbv` on `x86_64` (zero libgcc `__cpu_indicator_init`)
//! and Linux `getauxval` / Apple Silicon feature constants on `aarch64`.

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

pub use sift_abi::{
    SIFT_CPU_ARM_CRC32, SIFT_CPU_ARM_DOTPROD, SIFT_CPU_ARM_SVE, SIFT_CPU_ARM_SVE2, SIFT_CPU_AVX2,
    SIFT_CPU_AVX512, SIFT_CPU_AVX512_VBMI, SIFT_CPU_AVX512_VBMI2, SIFT_CPU_AVX512_VPOPCNT,
    SIFT_CPU_BMI2, SIFT_CPU_BMI2_FAST, SIFT_CPU_NEON, SIFT_CPU_POPCNT, SIFT_CPU_SSE42,
    SIFT_CPU_X86_V3, SIFT_CPU_X86_V4, SIFT_SIMD_AVX2, SIFT_SIMD_AVX512, SIFT_SIMD_NEON,
    SIFT_SIMD_SCALAR, SiftRsCpu,
};

/// Top SIMD level rank on the current architecture.
pub const SIFT_SIMD_TOP: u32 = if cfg!(all(target_arch = "aarch64", target_feature = "neon")) {
    SIFT_SIMD_NEON
} else {
    SIFT_SIMD_AVX512
};

/// Parsed `sift.simd` runtime selection mode.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum SimdMode {
    Scalar,
    Sse42,
    Avx2,
    Avx512,
    Neon,
    Auto,
}

impl SimdMode {
    /// Parses `sift.simd` setting values:
    /// `'scalar' | 'sse42' | 'avx2' | 'avx512' | 'neon' | 'auto'`.
    pub fn parse(name: &str) -> Option<Self> {
        if name.eq_ignore_ascii_case("scalar") {
            Some(Self::Scalar)
        } else if name.eq_ignore_ascii_case("sse42") {
            Some(Self::Sse42)
        } else if name.eq_ignore_ascii_case("avx2") {
            Some(Self::Avx2)
        } else if name.eq_ignore_ascii_case("avx512") {
            Some(Self::Avx512)
        } else if name.eq_ignore_ascii_case("neon") {
            Some(Self::Neon)
        } else if name.eq_ignore_ascii_case("auto") {
            Some(Self::Auto)
        } else {
            None
        }
    }

    /// Canonical lowercase name of this mode.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Scalar => "scalar",
            Self::Sse42 => "sse42",
            Self::Avx2 => "avx2",
            Self::Avx512 => "avx512",
            Self::Neon => "neon",
            Self::Auto => "auto",
        }
    }
}

/// Returns the architecture-appropriate name for a `SIFT_SIMD_*` level.
pub const fn simd_level_name(level: u32) -> &'static str {
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        if level >= SIFT_SIMD_NEON {
            "neon"
        } else {
            "scalar"
        }
    }
    #[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
    {
        match level {
            0 => "scalar",
            1 => "avx2",
            _ => "avx512",
        }
    }
}

/// Returns `true` for AMD Family `0x17` (Zen 1 / Zen 2), where `PDEP`/`PEXT`
/// are microcoded (~250 cycles) and `SIFT_CPU_BMI2_FAST` must be cleared.
#[inline]
pub const fn is_amd_slow_pdep(
    vendor_ebx: u32,
    vendor_ecx: u32,
    vendor_edx: u32,
    leaf1_eax: u32,
) -> bool {
    const AMD_EBX: u32 = 0x6874_7541; // "Auth"
    const AMD_EDX: u32 = 0x6974_6E65; // "enti"
    const AMD_ECX: u32 = 0x444D_4163; // "cAMD"
    if vendor_ebx != AMD_EBX || vendor_edx != AMD_EDX || vendor_ecx != AMD_ECX {
        return false;
    }
    let family = ((leaf1_eax >> 8) & 0xF) + ((leaf1_eax >> 20) & 0xFF);
    family == 0x17
}

#[cfg(all(not(feature = "simd-none"), not(miri), target_arch = "x86_64"))]
#[inline(never)]
#[target_feature(enable = "xsave")]
unsafe fn xgetbv0_xsave() -> u64 {
    // SAFETY: Caller verified CPUID.1:ECX.OSXSAVE (bit 27) is set before calling.
    unsafe { core::arch::x86_64::_xgetbv(0) }
}

/// Detects hardware and OS CPU capability flags without libgcc helpers.
pub fn detect_flags() -> u32 {
    #[cfg(any(feature = "simd-none", miri))]
    {
        0
    }
    #[cfg(all(not(feature = "simd-none"), not(miri), target_arch = "x86_64"))]
    {
        use core::arch::x86_64::{__cpuid, __cpuid_count};

        let leaf0 = __cpuid(0);
        let max_leaf = leaf0.eax;
        if max_leaf < 1 {
            return 0;
        }

        let leaf1 = __cpuid(1);
        let mut flags = 0u32;

        let has_fma = (leaf1.ecx & (1 << 12)) != 0;
        let has_sse42 = (leaf1.ecx & (1 << 20)) != 0;
        let has_movbe = (leaf1.ecx & (1 << 22)) != 0;
        let has_popcnt = (leaf1.ecx & (1 << 23)) != 0;
        let has_osxsave = (leaf1.ecx & (1 << 27)) != 0;
        let has_avx = (leaf1.ecx & (1 << 28)) != 0;
        let has_f16c = (leaf1.ecx & (1 << 29)) != 0;

        if has_popcnt {
            flags |= SIFT_CPU_POPCNT;
        }
        if has_sse42 {
            flags |= SIFT_CPU_SSE42;
        }

        let (ymm_ok, zmm_ok) = if has_osxsave {
            // SAFETY: OSXSAVE bit is set in CPUID leaf 1 ECX[27].
            let xcr0 = unsafe { xgetbv0_xsave() };
            let ymm = (xcr0 & 0x6) == 0x6;
            let zmm = (xcr0 & 0xE6) == 0xE6;
            (ymm, zmm)
        } else {
            (false, false)
        };

        let mut has_bmi1 = false;
        let mut has_bmi2 = false;
        let mut has_avx2 = false;
        let mut has_avx512_core = false;

        if max_leaf >= 7 {
            let leaf7 = __cpuid_count(7, 0);
            has_bmi1 = (leaf7.ebx & (1 << 3)) != 0;
            has_bmi2 = (leaf7.ebx & (1 << 8)) != 0;

            if has_bmi2 {
                flags |= SIFT_CPU_BMI2;
                if !is_amd_slow_pdep(leaf0.ebx, leaf0.ecx, leaf0.edx, leaf1.eax) {
                    flags |= SIFT_CPU_BMI2_FAST;
                }
            }

            if has_avx && ymm_ok && (leaf7.ebx & (1 << 5)) != 0 {
                has_avx2 = true;
                flags |= SIFT_CPU_AVX2;
            }

            if has_avx && zmm_ok {
                let f = (leaf7.ebx & (1 << 16)) != 0;
                let dq = (leaf7.ebx & (1 << 17)) != 0;
                let cd = (leaf7.ebx & (1 << 28)) != 0;
                let bw = (leaf7.ebx & (1 << 30)) != 0;
                let vl = (leaf7.ebx & (1 << 31)) != 0;
                if f && dq && cd && bw && vl {
                    has_avx512_core = true;
                    flags |= SIFT_CPU_AVX512;
                }
                if (leaf7.ecx & (1 << 1)) != 0 {
                    flags |= SIFT_CPU_AVX512_VBMI;
                }
                if (leaf7.ecx & (1 << 6)) != 0 {
                    flags |= SIFT_CPU_AVX512_VBMI2;
                }
                if (leaf7.ecx & (1 << 14)) != 0 {
                    flags |= SIFT_CPU_AVX512_VPOPCNT;
                }
            }
        }

        let v3 = has_avx2 && has_bmi1 && has_bmi2 && has_fma && has_popcnt && has_f16c && has_movbe;
        if v3 {
            flags |= SIFT_CPU_X86_V3;
            if has_avx512_core {
                flags |= SIFT_CPU_X86_V4;
            }
        }
        flags
    }
    #[cfg(all(
        not(feature = "simd-none"),
        not(miri),
        target_arch = "aarch64",
        target_os = "linux"
    ))]
    {
        const AT_HWCAP: core::ffi::c_ulong = 16;
        const AT_HWCAP2: core::ffi::c_ulong = 26;
        const HWCAP_CRC32: core::ffi::c_ulong = 1 << 7;
        const HWCAP_ASIMDDP: core::ffi::c_ulong = 1 << 20;
        const HWCAP_SVE: core::ffi::c_ulong = 1 << 22;
        const HWCAP2_SVE2: core::ffi::c_ulong = 1 << 1;

        unsafe extern "C" {
            fn getauxval(type_: core::ffi::c_ulong) -> core::ffi::c_ulong;
        }

        // SAFETY: `getauxval` is a standard Linux libc symbol taking a plain integer tag.
        let hwcap = unsafe { getauxval(AT_HWCAP) };
        // SAFETY: `getauxval` is a standard Linux libc symbol taking a plain integer tag.
        let hwcap2 = unsafe { getauxval(AT_HWCAP2) };

        let mut flags = SIFT_CPU_NEON;
        if (hwcap & HWCAP_CRC32) != 0 {
            flags |= SIFT_CPU_ARM_CRC32;
        }
        if (hwcap & HWCAP_ASIMDDP) != 0 {
            flags |= SIFT_CPU_ARM_DOTPROD;
        }
        if (hwcap & HWCAP_SVE) != 0 {
            flags |= SIFT_CPU_ARM_SVE;
        }
        if (hwcap2 & HWCAP2_SVE2) != 0 {
            flags |= SIFT_CPU_ARM_SVE2;
        }
        flags
    }
    #[cfg(all(
        not(feature = "simd-none"),
        not(miri),
        target_arch = "aarch64",
        target_os = "macos"
    ))]
    {
        SIFT_CPU_NEON | SIFT_CPU_ARM_CRC32 | SIFT_CPU_ARM_DOTPROD
    }
    #[cfg(all(
        not(feature = "simd-none"),
        not(miri),
        target_arch = "aarch64",
        not(target_os = "linux"),
        not(target_os = "macos")
    ))]
    {
        SIFT_CPU_NEON
    }
    #[cfg(all(
        not(feature = "simd-none"),
        not(miri),
        not(target_arch = "x86_64"),
        not(target_arch = "aarch64")
    ))]
    {
        0
    }
}

/// Computes the highest `SIFT_SIMD_*` level supported by `flags` on this architecture.
pub const fn level_from_flags(flags: u32) -> u32 {
    #[cfg(feature = "simd-none")]
    {
        let _ = flags;
        SIFT_SIMD_SCALAR
    }
    #[cfg(all(
        not(feature = "simd-none"),
        target_arch = "aarch64",
        target_feature = "neon"
    ))]
    {
        if (flags & SIFT_CPU_NEON) != 0 {
            SIFT_SIMD_NEON
        } else {
            SIFT_SIMD_SCALAR
        }
    }
    #[cfg(all(
        not(feature = "simd-none"),
        not(all(target_arch = "aarch64", target_feature = "neon"))
    ))]
    {
        let avx2 = SIFT_CPU_AVX2 | SIFT_CPU_BMI2 | SIFT_CPU_POPCNT;
        let avx512 = avx2
            | SIFT_CPU_AVX512
            | SIFT_CPU_AVX512_VPOPCNT
            | SIFT_CPU_AVX512_VBMI
            | SIFT_CPU_AVX512_VBMI2;

        if (flags & avx512) == avx512 {
            SIFT_SIMD_AVX512
        } else if (flags & avx2) == avx2 {
            SIFT_SIMD_AVX2
        } else {
            SIFT_SIMD_SCALAR
        }
    }
}

/// Detects the current CPU's capabilities and returns a `SiftRsCpu` snapshot with `active == detected`.
pub fn detect_cpu() -> SiftRsCpu {
    let flags = detect_flags();
    let detected = level_from_flags(flags);
    SiftRsCpu {
        flags,
        detected,
        active: detected,
    }
}

/// Atomic mirror of `SiftRsCpu` updated once at `sift_rs_init()` and whenever
/// `sift.simd` changes via `sift_rs_cpu_rebind()`.
#[derive(Debug)]
pub struct CpuState {
    flags: AtomicU32,
    detected: AtomicU32,
    active: AtomicU32,
    sse42_active: AtomicBool,
}

impl CpuState {
    pub const fn new() -> Self {
        Self {
            flags: AtomicU32::new(0),
            detected: AtomicU32::new(SIFT_SIMD_SCALAR),
            active: AtomicU32::new(SIFT_SIMD_SCALAR),
            sse42_active: AtomicBool::new(false),
        }
    }

    /// Rebinds this state from a C-ABI `SiftRsCpu` snapshot.
    pub fn rebind(&self, cpu: &SiftRsCpu) {
        let (detected, active, sse42) = if cfg!(feature = "simd-none") {
            (SIFT_SIMD_SCALAR, SIFT_SIMD_SCALAR, false)
        } else {
            let active = cpu.active.min(cpu.detected);
            let sse42 = active > SIFT_SIMD_SCALAR && (cpu.flags & SIFT_CPU_SSE42) != 0;
            (cpu.detected, active, sse42)
        };
        self.flags.store(cpu.flags, Ordering::Relaxed);
        self.detected.store(detected, Ordering::Relaxed);
        self.sse42_active.store(sse42, Ordering::Release);
        self.active.store(active, Ordering::Release);
    }

    /// Detects host capabilities and binds this state according to `mode`.
    pub fn rebind_mode(&self, mode: SimdMode) -> SiftRsCpu {
        let detected = detect_cpu();
        self.apply_mode(&detected, mode);
        self.snapshot()
    }

    /// Applies `mode` against an explicit detected CPU capability snapshot.
    pub fn apply_mode(&self, cpu: &SiftRsCpu, mode: SimdMode) {
        if cfg!(feature = "simd-none") {
            self.flags.store(cpu.flags, Ordering::Relaxed);
            self.detected.store(SIFT_SIMD_SCALAR, Ordering::Relaxed);
            self.sse42_active.store(false, Ordering::Release);
            self.active.store(SIFT_SIMD_SCALAR, Ordering::Release);
            return;
        }

        let (active, sse42) = match mode {
            SimdMode::Scalar => (SIFT_SIMD_SCALAR, false),
            SimdMode::Sse42 => (SIFT_SIMD_SCALAR, (cpu.flags & SIFT_CPU_SSE42) != 0),
            SimdMode::Avx2 => {
                #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
                let cap = SIFT_SIMD_TOP;
                #[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
                let cap = SIFT_SIMD_AVX2;
                (cap.min(cpu.detected), (cpu.flags & SIFT_CPU_SSE42) != 0)
            }
            SimdMode::Avx512 => (
                SIFT_SIMD_TOP.min(cpu.detected),
                (cpu.flags & SIFT_CPU_SSE42) != 0,
            ),
            SimdMode::Neon => {
                #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
                let cap = SIFT_SIMD_NEON;
                #[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
                let cap = SIFT_SIMD_TOP;
                (cap.min(cpu.detected), (cpu.flags & SIFT_CPU_SSE42) != 0)
            }
            SimdMode::Auto => (cpu.detected, (cpu.flags & SIFT_CPU_SSE42) != 0),
        };

        self.flags.store(cpu.flags, Ordering::Relaxed);
        self.detected.store(cpu.detected, Ordering::Relaxed);
        self.sse42_active.store(sse42, Ordering::Release);
        self.active.store(active, Ordering::Release);
    }

    #[inline]
    pub fn snapshot(&self) -> SiftRsCpu {
        let active = self.active.load(Ordering::Acquire);
        SiftRsCpu {
            flags: self.flags.load(Ordering::Relaxed),
            detected: self.detected.load(Ordering::Relaxed),
            active,
        }
    }

    #[inline]
    pub fn active_level(&self) -> u32 {
        self.active.load(Ordering::Acquire)
    }

    #[inline]
    pub fn has_flag(&self, bit: u32) -> bool {
        (self.flags.load(Ordering::Relaxed) & bit) != 0
    }

    #[inline(always)]
    pub fn use_sse42(&self) -> bool {
        if cfg!(feature = "simd-none") {
            return false;
        }
        self.sse42_active.load(Ordering::Acquire)
    }

    #[inline]
    pub fn use_avx2(&self) -> bool {
        if cfg!(feature = "simd-none") {
            return false;
        }
        let active = self.active.load(Ordering::Acquire);
        active >= SIFT_SIMD_AVX2
            && (self.flags.load(Ordering::Relaxed)
                & (SIFT_CPU_AVX2 | SIFT_CPU_BMI2 | SIFT_CPU_POPCNT))
                == (SIFT_CPU_AVX2 | SIFT_CPU_BMI2 | SIFT_CPU_POPCNT)
    }

    #[inline]
    pub fn use_avx2_bmi2_fast(&self) -> bool {
        self.use_avx2() && self.has_flag(SIFT_CPU_BMI2_FAST)
    }

    #[inline]
    pub fn use_avx512(&self) -> bool {
        if cfg!(feature = "simd-none") {
            return false;
        }
        let active = self.active.load(Ordering::Acquire);
        let need = SIFT_CPU_AVX512 | SIFT_CPU_AVX2 | SIFT_CPU_BMI2 | SIFT_CPU_POPCNT;
        active >= SIFT_SIMD_AVX512 && (self.flags.load(Ordering::Relaxed) & need) == need
    }

    #[inline]
    pub fn use_avx512_vpopcnt(&self) -> bool {
        self.use_avx512() && self.has_flag(SIFT_CPU_AVX512_VPOPCNT)
    }

    #[inline]
    pub fn use_avx512_vbmi2(&self) -> bool {
        self.use_avx512() && self.has_flag(SIFT_CPU_AVX512_VBMI2)
    }

    #[inline]
    pub fn use_neon(&self) -> bool {
        if cfg!(feature = "simd-none") {
            return false;
        }
        let active = self.active.load(Ordering::Acquire);
        active >= SIFT_SIMD_NEON && self.has_flag(SIFT_CPU_NEON)
    }

    #[inline]
    pub fn use_arm_crc32(&self) -> bool {
        if cfg!(feature = "simd-none") {
            return false;
        }
        let active = self.active.load(Ordering::Acquire);
        active > SIFT_SIMD_SCALAR && self.has_flag(SIFT_CPU_ARM_CRC32)
    }
}

impl Default for CpuState {
    fn default() -> Self {
        Self::new()
    }
}

static GLOBAL_CPU: CpuState = CpuState::new();

#[inline]
pub fn cpu_state() -> &'static CpuState {
    &GLOBAL_CPU
}

pub fn rebind(cpu: &SiftRsCpu) {
    GLOBAL_CPU.rebind(cpu);
}

/// Detects the current CPU and rebinds the global dispatch state to `mode`.
pub fn rebind_mode(mode: SimdMode) -> SiftRsCpu {
    GLOBAL_CPU.rebind_mode(mode)
}

/// Detects the current CPU and enables the best supported SIMD level (`SimdMode::Auto`).
pub fn init_auto() -> SiftRsCpu {
    GLOBAL_CPU.rebind_mode(SimdMode::Auto)
}
