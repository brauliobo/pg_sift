use crate::f2::storage::codec::kern::CSiftCpu;
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
use sift_abi::{SIFT_CPU_AVX2, SIFT_CPU_AVX512, SIFT_SIMD_AVX2, SIFT_SIMD_AVX512};
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
use sift_abi::{SIFT_CPU_NEON, SIFT_SIMD_NEON};
use sift_codec::kernels::{filter_vertical_rows, pack_stride};
use sift_pg_base::cpu::sift_cpu_register;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
use sift_pg_core::sys::simd::cfilt_kern::{
    sift_cf_bitmap_hpack_avx2, sift_cf_range_hpack_avx2, sift_cf_range_w8_avx2,
    sift_cf_set_hpack_avx2, sift_cf_vblock_bitmap_avx2, sift_cf_vblock_bitmap_avx512,
    sift_cf_vblock_set_avx2, sift_cf_vblock_set_avx512,
};
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
use sift_pg_core::sys::simd::cfilt_kern::{
    sift_cf_bitmap_hpack_neon, sift_cf_range_hpack_neon, sift_cf_range_w8_neon,
    sift_cf_set_hpack_neon, sift_cf_vblock_bitmap_neon, sift_cf_vblock_set_neon,
};
/// C-ABI mirror of `SiftCfSimdOps` in `src/col/granule/cfilt/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCfSimdOps {
    pub range_w8: unsafe extern "C" fn(p: *const u8, n: u32, a: u8, span: u8, out: *mut u64),
    pub range_hpack: unsafe extern "C" fn(
        packed: *const u8,
        bits: u32,
        n: u32,
        a: u32,
        span: u32,
        out: *mut u64,
    ) -> u32,
    pub bitmap_hpack: unsafe extern "C" fn(
        packed: *const u8,
        bits: u32,
        n: u32,
        bm: *const u64,
        lim: u64,
        out: *mut u64,
    ) -> u32,
    pub set_hpack: unsafe extern "C" fn(
        packed: *const u8,
        bits: u32,
        n: u32,
        vals: *const u32,
        nset: u32,
        out: *mut u64,
    ) -> u32,
    pub vblock_set: unsafe extern "C" fn(
        src: *const u8,
        w: u32,
        rows: u32,
        vals: *const u32,
        nset: u32,
        out: *mut u64,
    ),
    pub vblock_bitmap: unsafe extern "C" fn(
        src: *const u8,
        w: u32,
        rows: u32,
        bm: *const u64,
        lim: u64,
        out: *mut u64,
    ),
}
unsafe extern "C" {
    static sift_cpu: CSiftCpu;
}
unsafe extern "C" fn cf_range_w8_scalar(p: *const u8, n: u32, a: u8, span: u8, out: *mut u64) {
    let nw = (n as usize).div_ceil(64);
    if nw == 0 || p.is_null() || out.is_null() {
        return;
    }
    let (src, dst) = unsafe {
        (
            sift_pg_base::guard::opt_slice(p, n as usize),
            sift_pg_base::guard::opt_slice_mut(out, nw),
        )
    };
    for (w, slot) in dst.iter_mut().enumerate() {
        let base = w * 64;
        let cnt = 64.min((n as usize) - base);
        let mut m = 0u64;
        for j in 0..cnt {
            m |= u64::from(src[base + j].wrapping_sub(a) <= span) << j;
        }
        *slot = m;
    }
}
unsafe extern "C" fn cf_hpack_range_scalar(
    _p: *const u8,
    _b: u32,
    _n: u32,
    _a: u32,
    _s: u32,
    _o: *mut u64,
) -> u32 {
    0
}
unsafe extern "C" fn cf_hpack_bitmap_scalar(
    _p: *const u8,
    _b: u32,
    _n: u32,
    _bm: *const u64,
    _lim: u64,
    _o: *mut u64,
) -> u32 {
    0
}
unsafe extern "C" fn cf_hpack_set_scalar(
    _p: *const u8,
    _b: u32,
    _n: u32,
    _v: *const u32,
    _ns: u32,
    _o: *mut u64,
) -> u32 {
    0
}
unsafe extern "C" fn vblock_set_scalar(
    src: *const u8,
    w: u32,
    rows: u32,
    vals: *const u32,
    nset: u32,
    out: *mut u64,
) {
    unsafe {
        if rows == 0 || src.is_null() || out.is_null() {
            return;
        }
        let values = crate::guard::opt_slice(vals, nset as usize);
        let bytes = crate::guard::opt_slice(src, pack_stride(rows, w) * 4);
        let mask = crate::guard::opt_slice_mut(out, rows.div_ceil(2) as usize);
        filter_vertical_rows(bytes, w, rows, mask, |value| values.contains(&value));
    }
}
unsafe extern "C" fn vblock_bitmap_scalar(
    src: *const u8,
    w: u32,
    rows: u32,
    bm: *const u64,
    lim: u64,
    out: *mut u64,
) {
    unsafe {
        if rows == 0 || src.is_null() || out.is_null() {
            return;
        }
        let bitmap = crate::guard::opt_slice(bm, (lim >> 6) as usize + 1);
        let bytes = crate::guard::opt_slice(src, pack_stride(rows, w) * 4);
        let mask = crate::guard::opt_slice_mut(out, rows.div_ceil(2) as usize);
        filter_vertical_rows(bytes, w, rows, mask, |value| {
            !bitmap.is_empty()
                && u64::from(value) <= lim
                && bitmap[(value >> 6) as usize] & (1u64 << (value & 63)) != 0
        });
    }
}
static CF_SIMD_SCALAR: SiftCfSimdOps = SiftCfSimdOps {
    range_w8: cf_range_w8_scalar,
    range_hpack: cf_hpack_range_scalar,
    bitmap_hpack: cf_hpack_bitmap_scalar,
    set_hpack: cf_hpack_set_scalar,
    vblock_set: vblock_set_scalar,
    vblock_bitmap: vblock_bitmap_scalar,
};
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
static CF_SIMD_AVX2: SiftCfSimdOps = SiftCfSimdOps {
    range_w8: sift_cf_range_w8_avx2,
    range_hpack: sift_cf_range_hpack_avx2,
    bitmap_hpack: sift_cf_bitmap_hpack_avx2,
    set_hpack: sift_cf_set_hpack_avx2,
    vblock_set: sift_cf_vblock_set_avx2,
    vblock_bitmap: sift_cf_vblock_bitmap_avx2,
};
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
static CF_SIMD_AVX512: SiftCfSimdOps = SiftCfSimdOps {
    range_w8: sift_cf_range_w8_avx2,
    range_hpack: sift_cf_range_hpack_avx2,
    bitmap_hpack: sift_cf_bitmap_hpack_avx2,
    set_hpack: sift_cf_set_hpack_avx2,
    vblock_set: sift_cf_vblock_set_avx512,
    vblock_bitmap: sift_cf_vblock_bitmap_avx512,
};
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
static CF_SIMD_NEON: SiftCfSimdOps = SiftCfSimdOps {
    range_w8: sift_cf_range_w8_neon,
    range_hpack: sift_cf_range_hpack_neon,
    bitmap_hpack: sift_cf_bitmap_hpack_neon,
    set_hpack: sift_cf_set_hpack_neon,
    vblock_set: sift_cf_vblock_set_neon,
    vblock_bitmap: sift_cf_vblock_bitmap_neon,
};
#[unsafe(no_mangle)]
pub(super) static sift_cf_simd: AtomicPtr<SiftCfSimdOps> =
    AtomicPtr::new((&raw const CF_SIMD_SCALAR).cast_mut());
pub extern "C" fn sift_cf_simd_for(level: i32) -> *const SiftCfSimdOps {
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
    let active = unsafe { &*cpu }.active;
    sift_cf_simd.store(sift_cf_simd_for(active).cast_mut(), Ordering::Release);
}
static CF_SIMD_INIT_DONE: AtomicBool = AtomicBool::new(false);
#[unsafe(no_mangle)]
pub extern "C" fn sift_cf_simd_init() {
    if !CF_SIMD_INIT_DONE.swap(true, Ordering::AcqRel) {
        unsafe { sift_cpu_register(cfilt_rebind) };
    }
}
