//! C-ABI FFI exports for `src/col/granule/cfilt/simd.c` scalar baselines and
//! SIMD dispatch (`sift_cf_simd`, `sift_cf_simd_for`, `sift_cf_simd_init`).

use crate::core_runtime::cpu_api::sift_cpu_register;
use core::slice;
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
#[cfg(target_arch = "x86_64")]
use sift_abi::{SIFT_CPU_AVX2, SIFT_CPU_AVX512, SIFT_SIMD_AVX2, SIFT_SIMD_AVX512};
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
use sift_abi::{SIFT_CPU_NEON, SIFT_SIMD_NEON};

use crate::flip3_f2_storage::codec_kern_ffi::CSiftCpu;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
use crate::simd_ffi::cfilt_kern::{
    sift_cf_bitmap_hpack_avx2, sift_cf_range_hpack_avx2, sift_cf_range_w8_avx2,
    sift_cf_set_hpack_avx2, sift_cf_vblock_bitmap_avx2, sift_cf_vblock_bitmap_avx512,
    sift_cf_vblock_set_avx2, sift_cf_vblock_set_avx512,
};
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
use crate::simd_ffi::cfilt_kern::{
    sift_cf_bitmap_hpack_neon, sift_cf_range_hpack_neon, sift_cf_range_w8_neon,
    sift_cf_set_hpack_neon, sift_cf_vblock_bitmap_neon, sift_cf_vblock_set_neon,
};

/// C-ABI mirror of `SiftCfSimdOps` in `src/col/granule/cfilt/simd.h`.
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
    // SAFETY: caller guarantees `p` holds `n` bytes and `out` holds `ceil(n/64)` u64s.
    let src = unsafe { slice::from_raw_parts(p, n as usize) };
    // SAFETY: caller guarantees `out` holds `nw` writable u64s.
    let dst = unsafe { slice::from_raw_parts_mut(out, nw) };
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

#[inline]
unsafe fn vblock_lane(a: *const u8, l: usize, sh: u32, cross: bool, mask: u32) -> u32 {
    let mut b0 = [0u8; 4];
    // SAFETY: caller guarantees `a` holds 128 bytes (256 when `cross`).
    unsafe { core::ptr::copy_nonoverlapping(a.add(4 * l), b0.as_mut_ptr(), 4) };
    let x = u32::from_le_bytes(b0);
    if !cross {
        return (x >> sh) & mask;
    }
    let mut b1 = [0u8; 4];
    // SAFETY: `cross` implies a second 128-byte word lane follows `a`.
    unsafe { core::ptr::copy_nonoverlapping(a.add(128 + 4 * l), b1.as_mut_ptr(), 4) };
    let y = u32::from_le_bytes(b1);
    ((x >> sh) | (y << (32 - sh))) & mask
}

unsafe fn vblock_scan_scalar(
    src: *const u8,
    w: u32,
    rows: u32,
    vals: Option<&[u32]>,
    bm: *const u64,
    lim: u64,
    out: *mut u64,
) {
    if rows == 0 || src.is_null() || out.is_null() {
        return;
    }
    let mask = if w >= 32 { u32::MAX } else { (1u32 << w) - 1 };
    let mut lanes = [0u32; 32];
    for r in 0..rows {
        let bp = r * w;
        let sh = bp & 31;
        // SAFETY: `src` holds packed 32-lane vertical words for `rows` rows of width `w`.
        let a = unsafe { src.add(((bp >> 5) as usize) * 128) };
        let cross = sh + w > 32;
        for (l, slot) in lanes.iter_mut().enumerate() {
            // SAFETY: `a` points to valid packed vertical block data.
            *slot = unsafe { vblock_lane(a, l, sh, cross, mask) };
        }
        let mut rmask = 0u32;
        if let Some(vs) = vals {
            for (l, &lv) in lanes.iter().enumerate() {
                if vs.contains(&lv) {
                    rmask |= 1u32 << l;
                }
            }
        } else if !bm.is_null() {
            for (l, &lv) in lanes.iter().enumerate() {
                if u64::from(lv) <= lim {
                    // SAFETY: `lv <= lim` is within caller's bitmap `bm`.
                    let word = unsafe { *bm.add((lv >> 6) as usize) };
                    if ((word >> (lv & 63)) & 1) != 0 {
                        rmask |= 1u32 << l;
                    }
                }
            }
        }
        // SAFETY: `out` holds `ceil(rows / 2)` writable u64s.
        unsafe {
            let slot = out.add((r >> 1) as usize);
            if (r & 1) == 0 {
                *slot = u64::from(rmask);
            } else {
                *slot |= u64::from(rmask) << 32;
            }
        }
    }
}

unsafe extern "C" fn vblock_set_scalar(
    src: *const u8,
    w: u32,
    rows: u32,
    vals: *const u32,
    nset: u32,
    out: *mut u64,
) {
    let vs = {
        // SAFETY: caller guarantees `vals` holds `nset` readable u32s.
        unsafe { crate::guard::opt_slice(vals, nset as usize) }
    };
    // SAFETY: forwarded with validated slice.
    unsafe { vblock_scan_scalar(src, w, rows, Some(vs), core::ptr::null(), 0, out) };
}

unsafe extern "C" fn vblock_bitmap_scalar(
    src: *const u8,
    w: u32,
    rows: u32,
    bm: *const u64,
    lim: u64,
    out: *mut u64,
) {
    // SAFETY: forwarded with caller-validated bitmap pointer.
    unsafe { vblock_scan_scalar(src, w, rows, None, bm, lim, out) };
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

#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static sift_cf_simd: AtomicPtr<SiftCfSimdOps> =
    AtomicPtr::new((&raw const CF_SIMD_SCALAR).cast_mut());

#[unsafe(no_mangle)]
pub extern "C" fn sift_cf_simd_for(level: i32) -> *const SiftCfSimdOps {
    // SAFETY: `sift_cpu` is initialized at startup and read-only afterward.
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
    let _ = (
        eff,
        flags,
        SIFT_SIMD_AVX2,
        SIFT_SIMD_AVX512,
        SIFT_CPU_AVX2,
        SIFT_CPU_AVX512,
    );
    &raw const CF_SIMD_SCALAR
}

unsafe extern "C" fn cfilt_rebind(cpu: *const crate::core_runtime::cpu_api::CSiftCpu) {
    if cpu.is_null() {
        return;
    }
    // SAFETY: `cpu` is valid for the duration of the rebind callback.
    let active = unsafe { (*cpu).active };
    sift_cf_simd.store(sift_cf_simd_for(active).cast_mut(), Ordering::Release);
}

static CF_SIMD_INIT_DONE: AtomicBool = AtomicBool::new(false);

#[unsafe(no_mangle)]
pub extern "C" fn sift_cf_simd_init() {
    if !CF_SIMD_INIT_DONE.swap(true, Ordering::AcqRel) {
        // SAFETY: `sift_cpu_register` accepts a valid C callback pointer.
        unsafe {
            sift_cpu_register(cfilt_rebind);
        }
    }
}
