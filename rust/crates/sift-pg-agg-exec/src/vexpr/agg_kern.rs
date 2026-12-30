use core::ffi::{c_int, c_void};
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use sift_abi::{SIFT_SIMD_AVX2, SIFT_SIMD_AVX512, SIFT_SIMD_NEON};
use sift_pg_core::sys::runtime::cpu_api::{CSiftCpu, sift_cpu, sift_cpu_register};
use sift_pg_core::sys::simd::agg_kern::{
    SiftAggKernels, SiftStrView, agg_hash_bytes, sift_aggkern_avx2, sift_aggkern_avx512,
    sift_aggkern_neon,
};
use sift_simd::agg::hash1;
#[unsafe(no_mangle)]
pub static sift_aggkern_scalar: SiftAggKernels = sift_aggkern_neon;
#[unsafe(no_mangle)]
pub static sift_aggk: AtomicPtr<SiftAggKernels> =
    AtomicPtr::new((&raw const sift_aggkern_scalar).cast_mut());
static AGGKERN_INIT_DONE: AtomicBool = AtomicBool::new(false);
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
        let active = unsafe { (*cpu).active };
        sift_aggk.store(sift_aggkern_for(active).cast_mut(), Ordering::Release);
    }
}
pub extern "C" fn sift_aggkern_init() {
    if AGGKERN_INIT_DONE.swap(true, Ordering::Relaxed) {
        return;
    }
    unsafe { sift_cpu_register(aggkern_rebind) };
}
pub extern "C" fn sift_aggk_hash_init() {}
#[inline(always)]
fn word_at(bytes: &[u8]) -> u64 {
    let mut buf = [0u8; 8];
    let n = bytes.len().min(8);
    buf[..n].copy_from_slice(&bytes[..n]);
    u64::from_le_bytes(buf)
}
use sift_pg_core::sys::simd::agg_kern::agg_hash_core as hash_core;
#[inline(always)]
pub(crate) fn agg_hash_lenpfx(bytes: &[u8]) -> u64 {
    let len = bytes.len() as u32;
    let first = word_at(&bytes[..bytes.len().min(4)]);
    let w0 = u64::from(len) | (first << 32);
    let rest = if bytes.len() > 4 { &bytes[4..] } else { &[] };
    hash_core(w0, rest, len.wrapping_add(4))
}
pub unsafe extern "C" fn sift_aggk_hash_bytes(p: *const c_void, len: u32) -> u64 {
    let bytes = if len == 0 || p.is_null() {
        &[]
    } else {
        unsafe { crate::guard::opt_slice(p.cast::<u8>(), len as usize) }
    };
    agg_hash_bytes(bytes)
}
pub unsafe extern "C" fn sift_aggk_hash_lenpfx(p: *const c_void, len: u32) -> u64 {
    let bytes = if len == 0 || p.is_null() {
        &[]
    } else {
        unsafe { crate::guard::opt_slice(p.cast::<u8>(), len as usize) }
    };
    agg_hash_lenpfx(bytes)
}
pub unsafe fn sift_aggk_hash_str_batch(
    h: *mut u64,
    v: *const SiftStrView,
    valid: *const u64,
    sel: *const u16,
    n: u16,
) {
    let n_u = usize::from(n);
    if n_u == 0 {
        return;
    }
    let (h_out, sel_s, max_row) = unsafe {
        let h_out = crate::guard::opt_slice_mut(h, n_u);
        let sel_s = (!sel.is_null()).then(|| crate::guard::opt_slice(sel, n_u));
        let max_row = match sel_s {
            Some(s) => s
                .iter()
                .copied()
                .map(usize::from)
                .max()
                .map_or(0, |m| m + 1),
            None => n_u,
        };
        (h_out, sel_s, max_row)
    };
    let (views, valid_s) = unsafe {
        (
            crate::guard::opt_slice(v, max_row),
            (!valid.is_null()).then(|| crate::guard::opt_slice(valid, max_row.div_ceil(64))),
        )
    };
    for (k, out_h) in h_out.iter_mut().enumerate() {
        let r = sel_s.map_or(k, |s| usize::from(s[k]));
        if let Some(val) = valid_s
            && ((val[r >> 6] >> (r & 63)) & 1) == 0
        {
            continue;
        }
        let s = &views[r];
        let slen = s.len as usize;
        let hv = if slen <= 12 {
            let mut inline = [0u8; 12];
            inline[0..4].copy_from_slice(&s.prefix);
            inline[4..12].copy_from_slice(&s.u.to_le_bytes());
            agg_hash_lenpfx(&inline[..slen])
        } else {
            let bytes = unsafe {
                crate::guard::opt_slice(core::ptr::with_exposed_provenance(s.u as usize), slen)
            };
            agg_hash_lenpfx(bytes)
        };
        *out_h = hash1(hv);
    }
}
