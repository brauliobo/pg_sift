//! Portable Rust replacement for `src/bm25/kernels/kernels.c` (deleted).
//!
//! Exports the scalar kernel table, SIMD dispatch pointer (`sift_kern`), BM25
//! score constants/bounds, TF stream encoder, and top-k min-heap. Bit-identical
//! to the C reference across PostgreSQL, SQLite, and MariaDB (no FMA / `mul_add`).

use core::ffi::c_int;
use core::ptr;
use core::slice;
use core::sync::atomic::{AtomicPtr, Ordering};
use sift_abi::SIFT_CPU_BMI2_FAST;
use sift_abi::SIFT_SIMD_AVX2;
use sift_abi::SIFT_SIMD_AVX512;
#[cfg(target_arch = "aarch64")]
use sift_abi::SIFT_SIMD_NEON;
use sift_abi::SIFT_SIMD_SCALAR;

use sift_bm25::rank::{
    Bm25Params, bm25_idf, bm25_term_weight, bound_u8, tf_encode_slice, topk_push_by, topk_sort_by,
    ub_weight,
};

use crate::simd_ffi::bm25_kern::{
    SiftBm25, SiftBm25Kernels, SiftTfPos, attr_mask_scalar_rs, bm25_accum_scalar_rs,
    bm25_sel_scalar_rs, expand_scalar_rs, knorm_scalar_rs, max_merge_scalar_rs, prune_gt_scalar_rs,
    select_gt_scalar_rs, sift_kernels_avx2, sift_kernels_avx2_nopdep, sift_kernels_avx512,
    sift_kernels_neon, tf_decode_scalar_rs, ub_accum_scalar_rs, vm_scalar_rs,
};

/// C-ABI mirror of `SiftHit` in `src/bm25/kernels/kernels.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftHit {
    pub key: u64,
    pub score: f32,
}

/// C-ABI mirror of `SiftLazyHit` in `src/bm25/kernels/kernels.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftLazyHit {
    pub key: u64,
    pub score: f32,
    pub seg: i32,
}

/// C-ABI mirror of `SiftTopK` in `src/bm25/kernels/kernels.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftTopK {
    pub hit: *mut SiftHit,
    pub k: i64,
    pub n: i64,
    pub cap: i64,
    pub tie: *mut SiftHit,
    pub ntie: i64,
    pub tiecap: i64,
    pub lazy: *mut SiftLazyHit,
    pub nlazy: i64,
    pub lazycap: i64,
    pub floor: f32,
}

use crate::core_runtime::cpu_api::{CSiftCpu, sift_cpu, sift_cpu_register};

/// Scalar kernel dispatch table exported as `sift_kernels_scalar`.
#[unsafe(no_mangle)]
pub static sift_kernels_scalar: SiftBm25Kernels = SiftBm25Kernels {
    expand: expand_scalar_rs,
    tf_decode: tf_decode_scalar_rs,
    knorm: knorm_scalar_rs,
    bm25_accum: bm25_accum_scalar_rs,
    bm25_sel: bm25_sel_scalar_rs,
    prune_gt: prune_gt_scalar_rs,
    max_merge: max_merge_scalar_rs,
    ub_accum: sift_kern_ub_accum,
    select_gt: select_gt_scalar_rs,
    vm_allvisible: vm_scalar_rs,
    attr_mask: attr_mask_scalar_rs,
};

/// Active kernel dispatch table pointer exported as `sift_kern`.
#[unsafe(no_mangle)]
pub static sift_kern: AtomicPtr<SiftBm25Kernels> =
    AtomicPtr::new((&raw const sift_kernels_scalar).cast_mut());

/// # Safety
/// Caller guarantees `ub` and `bounds` have at least `n` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_kern_ub_accum(ub: *mut f32, bounds: *const u8, w: f32, n: c_int) {
    // SAFETY: forwarded from C caller with identical contract.
    unsafe { ub_accum_scalar_rs(ub, bounds, w, n) }
}

/// Selects the kernel table for `level` based on `sift_cpu` capabilities.
#[unsafe(no_mangle)]
pub extern "C" fn sift_kernels_for(level: u32) -> *const SiftBm25Kernels {
    let detected = sift_cpu.detected.load(Ordering::Relaxed);
    let _flags = sift_cpu.flags.load(Ordering::Relaxed);
    if level > detected as u32 {
        return ptr::null();
    }
    #[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
    if level == SIFT_SIMD_NEON {
        return &raw const sift_kernels_neon;
    }
    #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
    {
        if level == SIFT_SIMD_AVX512 {
            return &raw const sift_kernels_avx512;
        }
        if level == SIFT_SIMD_AVX2 {
            return if (_flags & SIFT_CPU_BMI2_FAST) != 0 {
                &raw const sift_kernels_avx2
            } else {
                &raw const sift_kernels_avx2_nopdep
            };
        }
    }
    let _ = (
        SIFT_SIMD_SCALAR,
        SIFT_SIMD_AVX2,
        SIFT_SIMD_AVX512,
        SIFT_CPU_BMI2_FAST,
        &raw const sift_kernels_avx2,
        &raw const sift_kernels_avx2_nopdep,
        &raw const sift_kernels_avx512,
        &raw const sift_kernels_neon,
    );
    &raw const sift_kernels_scalar
}

unsafe extern "C" fn kernels_rebind(cpu: *const CSiftCpu) {
    let active = if cpu.is_null() {
        SIFT_SIMD_SCALAR
    } else {
        // SAFETY: `sift_cpu_register` invokes callback with `&sift_cpu`.
        unsafe { (*cpu).active as u32 }
    };
    let tbl = sift_kernels_for(active);
    let chosen = if tbl.is_null() {
        &raw const sift_kernels_scalar
    } else {
        tbl
    };
    sift_kern.store(chosen.cast_mut(), Ordering::Release);
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_kernels_init() {
    // SAFETY: registers a plain `extern "C"` callback with `sift_cpu_register`.
    unsafe { sift_cpu_register(kernels_rebind) };
}

/// # Safety
/// `bm` must point to a valid writable `SiftBm25`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_kern_bm25_init(bm: *mut SiftBm25, k1: f32, b: f32, avgdl: f32) {
    // SAFETY: caller guarantees valid `bm`.
    unsafe {
        (*bm).k1 = k1;
        (*bm).b = b;
        (*bm).avgdl = avgdl;
        (*bm).c0 = k1 * (1.0f32 - b);
        (*bm).c1 = (k1 * b) / avgdl;
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_kern_idf(ndocs: f64, df: f64) -> f32 {
    bm25_idf(ndocs, df)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_kern_term_weight(boost: f32, idf: f32, k1: f32) -> f32 {
    bm25_term_weight(boost, idf, k1)
}

/// # Safety
/// `ref_bm` must point to a valid `SiftBm25`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_kern_bound_u8(ref_bm: *const SiftBm25, tf: u32, dl: u32) -> u8 {
    // SAFETY: caller guarantees valid `ref_bm`.
    let r = unsafe { &*ref_bm };
    let params = Bm25Params {
        k1: r.k1,
        b: r.b,
        avgdl: r.avgdl,
        c0: r.c0,
        c1: r.c1,
    };
    bound_u8(&params, tf, dl)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_kern_ub_weight(
    w: f32,
    avgdl_now: f64,
    avgdl_ref: f64,
    nterms: c_int,
) -> f32 {
    ub_weight(w, avgdl_now, avgdl_ref, nterms.max(0) as usize)
}

/// # Safety
/// Caller guarantees `l1`, `nib`, `esc`, `pos`, and `tf` are valid for `count` postings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_kern_tf_encode(
    l1: *mut u8,
    nib: *mut u8,
    esc: *mut u8,
    pos: *mut SiftTfPos,
    tf: *const u8,
    count: u32,
) {
    if count == 0 {
        return;
    }
    // SAFETY: caller guarantees valid stream buffers for `count` postings and valid `pos`.
    let (p, tf_s) = unsafe { (&mut *pos, slice::from_raw_parts(tf, count as usize)) };
    let l1_len = ((p.rank as usize) + (count as usize)).div_ceil(8);
    let nib_len = ((p.nib as usize) + (count as usize)).div_ceil(2);
    let esc_len = (p.esc as usize) + (count as usize);
    // SAFETY: caller guarantees stream buffers accommodate up to `count` encoded entries.
    let (l1_s, nib_s, esc_s) = unsafe {
        (
            slice::from_raw_parts_mut(l1, l1_len),
            crate::guard::opt_slice_mut(nib, nib_len),
            crate::guard::opt_slice_mut(esc, esc_len),
        )
    };
    tf_encode_slice(
        l1_s,
        nib_s,
        esc_s,
        &mut p.rank,
        &mut p.nib,
        &mut p.esc,
        tf_s,
    );
}

/// # Safety
/// `t` must point to a valid writable `SiftTopK`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_kern_topk_init(
    t: *mut SiftTopK,
    buf: *mut SiftHit,
    cap: i64,
    k: i64,
) {
    // SAFETY: caller guarantees valid `t`.
    unsafe {
        (*t).hit = buf;
        (*t).cap = cap;
        (*t).k = k;
        (*t).n = 0;
        (*t).tie = ptr::null_mut();
        (*t).ntie = 0;
        (*t).tiecap = 0;
        (*t).lazy = ptr::null_mut();
        (*t).nlazy = 0;
        (*t).lazycap = 0;
        (*t).floor = f32::NEG_INFINITY;
    }
}

/// # Safety
/// `t` must point to a valid `SiftTopK` (with valid `hit[0]` when `n >= k`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_kern_topk_theta(t: *const SiftTopK) -> f32 {
    // SAFETY: caller guarantees valid `t` and heap root when `n >= k`.
    unsafe {
        let tk = &*t;
        if tk.n < tk.k {
            tk.floor
        } else {
            let root_down = (*tk.hit).score.next_down();
            if tk.floor > root_down {
                tk.floor
            } else {
                root_down
            }
        }
    }
}

#[inline]
fn hit_better(a: &SiftHit, b: &SiftHit) -> bool {
    a.score > b.score || (a.score == b.score && a.key < b.key)
}

/// # Safety
/// `t` must point to a valid `SiftTopK` with space for the push.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_kern_topk_push(t: *mut SiftTopK, s: f32, key: u64) {
    // SAFETY: caller guarantees valid `t` and `hit` buffer capacity `>= k`.
    let tk = unsafe { &mut *t };
    let k = tk.k.max(0) as usize;
    let mut n = tk.n.max(0) as usize;
    // SAFETY: `tk.hit` has capacity for `k.max(n + 1)` entries.
    let slice = unsafe { slice::from_raw_parts_mut(tk.hit, k.max(n + 1)) };
    topk_push_by(slice, &mut n, k, SiftHit { key, score: s }, hit_better);
    tk.n = n as i64;
}

/// # Safety
/// `t` must point to a valid `SiftTopK` with `n` valid entries in `hit`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_kern_topk_sort(t: *mut SiftTopK) -> i64 {
    // SAFETY: caller guarantees valid `t` and `hit[0..n]`.
    let tk = unsafe { &mut *t };
    let n = tk.n.max(0) as usize;
    if n <= 1 || tk.hit.is_null() {
        return tk.n;
    }
    // SAFETY: `tk.hit` has `n` valid entries.
    let slice = unsafe { slice::from_raw_parts_mut(tk.hit, n) };
    topk_sort_by(slice, hit_better);
    tk.n
}
