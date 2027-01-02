use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
use sift_abi::{SIFT_CPU_AVX2, SIFT_CPU_AVX512, SIFT_SIMD_AVX2, SIFT_SIMD_AVX512};
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
use sift_abi::{SIFT_CPU_NEON, SIFT_SIMD_NEON};
use sift_pg_base::abi::engine::CSiftCpu;
use sift_pg_base::cpu::sift_cpu_register;

/// C-ABI mirror of `SiftCfSimdOps` in `src/col/granule/cfilt/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCfSimdOps {
    pub range_w8: unsafe fn(p: &[u8], a: u8, span: u8, out: &mut [u64]),
    pub range_hpack: unsafe fn(packed: &[u8], bits: u32, n: u32, a: u32, span: u32, out: &mut [u64]) -> u32,
    pub bitmap_hpack: unsafe fn(packed: &[u8], bits: u32, n: u32, bm: &[u64], lim: u64, out: &mut [u64]) -> u32,
    pub set_hpack: unsafe fn(packed: &[u8], bits: u32, n: u32, vals: &[u32], out: &mut [u64]) -> u32,
}
unsafe extern "C" {
    static sift_cpu: CSiftCpu;
}

macro_rules! range_w8_slot {
    ($(#[$feat:meta])* $vis:vis $name:ident = $inner:path) => {
        $(#[$feat])*
        $vis unsafe fn $name(p: &[u8], a: u8, span: u8, out: &mut [u64]) {
            if out.is_empty() || p.is_empty() {
                return;
            }
            $inner(p, a, span, out);
        }
    };
}

range_w8_slot!(cf_range_w8_scalar = sift_simd::codec::range_u8_scalar);

fn cf_hpack_range_scalar(_p: &[u8], _b: u32, _n: u32, _a: u32, _s: u32, _o: &mut [u64]) -> u32 {
    0
}
fn cf_hpack_bitmap_scalar(_p: &[u8], _b: u32, _n: u32, _bm: &[u64], _lim: u64, _o: &mut [u64]) -> u32 {
    0
}
fn cf_hpack_set_scalar(_p: &[u8], _b: u32, _n: u32, _v: &[u32], _o: &mut [u64]) -> u32 {
    0
}

#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod x86 {
    range_w8_slot!(
        #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
        pub(super) range_w8_avx2 = sift_simd::codec::range_u8_avx2
    );
    range_w8_slot!(
        #[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
        pub(super) range_w8_avx512 = sift_simd::codec::range_u8_avx512
    );

    macro_rules! hpack_slot {
        ($name:ident($($arg:ident: $ty:ty),*) => |$p:ident, $b:ident, $n:ident, $o:ident| $body:expr) => {
            #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
            pub(super) unsafe fn $name(
                $p: &[u8],
                $b: u32,
                $n: u32,
                $($arg: $ty,)*
                $o: &mut [u64],
            ) -> u32 {
                $body
            }
        };
    }

    hpack_slot!(range_hpack_avx2(a: u32, span: u32) => |p, b, n, o| sift_simd::codec::hpack_range_avx2(p, b, n, a, span, o));
    hpack_slot!(bitmap_hpack_avx2(bm: &[u64], lim: u64) => |p, b, n, o| {
        sift_simd::codec::hpack_bitmap_avx2(p, b, n, bm, lim, o)
    });
    hpack_slot!(set_hpack_avx2(vals: &[u32]) => |p, b, n, o| {
        sift_simd::codec::hpack_set_avx2(p, b, n, vals, o)
    });
}

#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
range_w8_slot!(
    #[target_feature(enable = "neon")]
    cf_range_w8_neon = sift_simd::codec::range_u8_neon
);

static CF_SIMD_SCALAR: SiftCfSimdOps = SiftCfSimdOps {
    range_w8: cf_range_w8_scalar,
    range_hpack: cf_hpack_range_scalar,
    bitmap_hpack: cf_hpack_bitmap_scalar,
    set_hpack: cf_hpack_set_scalar,
};
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
static CF_SIMD_AVX2: SiftCfSimdOps = SiftCfSimdOps {
    range_w8: x86::range_w8_avx2,
    range_hpack: x86::range_hpack_avx2,
    bitmap_hpack: x86::bitmap_hpack_avx2,
    set_hpack: x86::set_hpack_avx2,
};
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
static CF_SIMD_AVX512: SiftCfSimdOps = SiftCfSimdOps {
    range_w8: x86::range_w8_avx512,
    range_hpack: x86::range_hpack_avx2,
    bitmap_hpack: x86::bitmap_hpack_avx2,
    set_hpack: x86::set_hpack_avx2,
};
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
static CF_SIMD_NEON: SiftCfSimdOps = SiftCfSimdOps {
    range_w8: cf_range_w8_neon,
    range_hpack: cf_hpack_range_scalar,
    bitmap_hpack: cf_hpack_bitmap_scalar,
    set_hpack: cf_hpack_set_scalar,
};
#[unsafe(no_mangle)]
pub(super) static sift_cf_simd: AtomicPtr<SiftCfSimdOps> = AtomicPtr::new((&raw const CF_SIMD_SCALAR).cast_mut());
pub extern "C" fn sift_cf_simd_for(level: i32) -> *const SiftCfSimdOps {
    // SAFETY: `sift_cpu` is a static C struct initialized at library startup.
    let (detected, flags) = unsafe { (sift_cpu.detected, sift_cpu.flags) };
    let eff = level.min(detected);
    #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
    {
        if eff >= SIFT_SIMD_AVX512 as i32 && (flags & SIFT_CPU_AVX512) != 0 {
            return &raw const CF_SIMD_AVX512;
        }
        if eff >= SIFT_SIMD_AVX2 as i32 && (flags & SIFT_CPU_AVX2) != 0 {
            return &raw const CF_SIMD_AVX2;
        }
    }
    #[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
    {
        if eff >= SIFT_SIMD_NEON as i32 && (flags & SIFT_CPU_NEON) != 0 {
            return &raw const CF_SIMD_NEON;
        }
    }
    let _ = (eff, flags);
    &raw const CF_SIMD_SCALAR
}
unsafe extern "C" fn cfilt_rebind(cpu: *const sift_pg_base::abi::engine::CSiftCpu) {
    if cpu.is_null() {
        return;
    }
    // SAFETY: caller checked `cpu` is non-null and points to a valid `CSiftCpu`.
    let active = unsafe { &*cpu }.active;
    sift_cf_simd.store(sift_cf_simd_for(active).cast_mut(), Ordering::Release);
}
static CF_SIMD_INIT_DONE: AtomicBool = AtomicBool::new(false);
#[unsafe(no_mangle)]
pub extern "C" fn sift_cf_simd_init() {
    if !CF_SIMD_INIT_DONE.swap(true, Ordering::AcqRel) {
        // SAFETY: `cfilt_rebind` is a valid C callback registered once at init.
        unsafe { sift_cpu_register(cfilt_rebind) };
    }
}
