//! Portable scalar aggregation kernels, SIMD dispatch, and 3-lane CRC32C byte/string
//! hashing replacing `src/agg/kern/{cmp,hash,kern,sbbf}.c`.

use core::ffi::{c_int, c_void};
use core::slice;
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

use sift_abi::{SIFT_SIMD_AVX2, SIFT_SIMD_AVX512, SIFT_SIMD_NEON};
use sift_simd::agg::hash1;

use sift_pg_core::sys::runtime::cpu_api::{CSiftCpu, sift_cpu, sift_cpu_register};
use sift_pg_core::sys::simd::agg_kern::{
    SiftAggKernels, SiftStrView, agg_hash_bytes, sift_aggkern_avx2, sift_aggkern_avx512,
    sift_aggkern_neon,
};

/// Exported scalar `SiftAggKernels` table (`sift_aggkern_scalar`).
#[unsafe(no_mangle)]
pub static sift_aggkern_scalar: SiftAggKernels = sift_aggkern_neon;

/// Active global aggregation-kernel dispatch table pointer (`sift_aggk`).
#[unsafe(no_mangle)]
pub static sift_aggk: AtomicPtr<SiftAggKernels> =
    AtomicPtr::new((&raw const sift_aggkern_scalar).cast_mut());

static AGGKERN_INIT_DONE: AtomicBool = AtomicBool::new(false);

/// Returns the `SiftAggKernels` dispatch table for `level` capped by `sift_cpu.detected`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_aggkern_for(level: c_int) -> *const SiftAggKernels {
    let det = sift_cpu.detected.load(Ordering::Relaxed);
    let eff = (level.max(0) as u32).min(det.max(0) as u32);
    #[cfg(target_arch = "aarch64")]
    if eff >= SIFT_SIMD_NEON {
        return &raw const sift_aggkern_neon;
    }
    #[cfg(target_arch = "x86_64")]
    {
        if eff >= SIFT_SIMD_AVX512 {
            return &raw const sift_aggkern_avx512;
        }
        if eff >= SIFT_SIMD_AVX2 {
            return &raw const sift_aggkern_avx2;
        }
    }
    let _ = (eff, SIFT_SIMD_AVX2, SIFT_SIMD_AVX512, SIFT_SIMD_NEON);
    let _ = (
        &raw const sift_aggkern_avx2,
        &raw const sift_aggkern_avx512,
        &raw const sift_aggkern_neon,
    );
    &raw const sift_aggkern_scalar
}

unsafe extern "C" fn aggkern_rebind(cpu: *const CSiftCpu) {
    if !cpu.is_null() {
        // SAFETY: `cpu` is valid; reads `(*cpu).active`.
        let active = unsafe { (*cpu).active };
        sift_aggk.store(sift_aggkern_for(active).cast_mut(), Ordering::Release);
    }
}

/// Registers the aggregation-kernel rebind callback with `sift_cpu` (`sift_aggkern_init`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_aggkern_init() {
    if AGGKERN_INIT_DONE.swap(true, Ordering::Relaxed) {
        return;
    }
    // SAFETY: registers valid C-ABI callback with `sift_cpu_register`.
    unsafe { sift_cpu_register(aggkern_rebind) };
}

/// Initializes byte-hashing dispatch (`sift_aggk_hash_init`).
/// Rust's `sift_simd::agg::crc32c_update` tracks CPU state directly via `sift_simd::rebind`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_aggk_hash_init() {}

#[inline(always)]
fn word_at(bytes: &[u8]) -> u64 {
    let mut buf = [0u8; 8];
    let n = bytes.len().min(8);
    buf[..n].copy_from_slice(&bytes[..n]);
    u64::from_le_bytes(buf)
}

#[inline(always)]
fn hash_core(w0: u64, r: &[u8], total: u32) -> u64 {
    sift_pg_core::sys::simd::agg_kern::agg_hash_core(w0, r, total)
}

#[inline(always)]
pub(crate) fn agg_hash_lenpfx(bytes: &[u8]) -> u64 {
    let len = bytes.len() as u32;
    let first = word_at(&bytes[..bytes.len().min(4)]);
    let w0 = u64::from(len) | (first << 32);
    let rest = if bytes.len() > 4 { &bytes[4..] } else { &[] };
    hash_core(w0, rest, len.wrapping_add(4))
}

/// 3-lane CRC32C byte hash (`sift_aggk_hash_bytes`).
///
/// # Safety
/// If `len > 0`, `p` must point to `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_aggk_hash_bytes(p: *const c_void, len: u32) -> u64 {
    let bytes = if len == 0 || p.is_null() {
        &[]
    } else {
        // SAFETY: caller guarantees `p` holds `len` readable bytes.
        unsafe { slice::from_raw_parts(p.cast::<u8>(), len as usize) }
    };
    agg_hash_bytes(bytes)
}

/// 3-lane CRC32C length-prefixed byte hash (`sift_aggk_hash_lenpfx`).
///
/// # Safety
/// If `len > 0`, `p` must point to `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_aggk_hash_lenpfx(p: *const c_void, len: u32) -> u64 {
    let bytes = if len == 0 || p.is_null() {
        &[]
    } else {
        // SAFETY: caller guarantees `p` holds `len` readable bytes.
        unsafe { slice::from_raw_parts(p.cast::<u8>(), len as usize) }
    };
    agg_hash_lenpfx(bytes)
}

/// Batched wide-key byte hash (`sift_aggk_hash_wide_batch`).
///
/// # Safety
/// `h`, `off`, `len`, and `nulls` must cover `n` elements; each `(buf + off[k])[..len[k]]`
/// must be readable.
pub unsafe extern "C" fn sift_aggk_hash_wide_batch(
    h: *mut u64,
    buf: *const u8,
    off: *const u32,
    len: *const u32,
    nulls: *const u64,
    n: u16,
) {
    for k in 0..usize::from(n) {
        // SAFETY: caller guarantees `off[k]`, `len[k]`, `nulls[k]`, `h[k]` and slice bounds.
        unsafe {
            let l = *len.add(k) as usize;
            let bytes = if l == 0 || buf.is_null() {
                &[]
            } else {
                slice::from_raw_parts(buf.add(*off.add(k) as usize), l)
            };
            *h.add(k) = hash1(agg_hash_bytes(bytes) ^ *nulls.add(k));
        }
    }
}

/// Batched `SiftStrView` hash (`sift_aggk_hash_str_batch`).
///
/// # Safety
/// `h` and `sel` must cover `n` elements; for each valid selected row `r = sel[k]`,
/// `v[r]` and its backing bytes must be readable.
pub unsafe extern "C" fn sift_aggk_hash_str_batch(
    h: *mut u64,
    v: *const SiftStrView,
    valid: *const u64,
    sel: *const u16,
    n: u16,
) {
    for k in 0..usize::from(n) {
        // SAFETY: caller guarantees `sel[k]`, `valid`, `v[r]`, and `h[k]` are valid.
        unsafe {
            let r = if sel.is_null() {
                k
            } else {
                usize::from(*sel.add(k))
            };
            if !valid.is_null() && ((*valid.add(r >> 6) >> (r & 63)) & 1) == 0 {
                continue;
            }
            let s = &*v.add(r);
            let slen = s.len as usize;
            let hv = if slen <= 12 {
                let mut inline = [0u8; 12];
                inline[0..4].copy_from_slice(&s.prefix);
                inline[4..12].copy_from_slice(&s.u.to_le_bytes());
                agg_hash_lenpfx(&inline[..slen])
            } else {
                let bytes = slice::from_raw_parts(s.u as usize as *const u8, slen);
                agg_hash_lenpfx(bytes)
            };
            *h.add(k) = hash1(hv);
        }
    }
}
