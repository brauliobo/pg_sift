//! C-ABI FFI exports for `SiftFilterMasks` (`src/agg/filter/ffi.h`),
//! replacing `src/agg/filter/pivot.c` and backed by `sift_vec::filter::pivot_transpose64`.

use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::HostMemCtx;
use sift_vec::{PIVOT_MAX_FILTERS, VEC_LEN, VEC_WORDS, pivot_transpose64};

use crate::c_host::sift_host_free;

use crate::abi::vec::{CSiftBatchSel, host_alloc_in};

/// Opaque C-ABI backing struct for `SiftFilterMasks` (`src/agg/filter/ffi.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftFilterMasks {
    pub cx: *mut HostMemCtx,
    pub nfilters: c_int,
    pub n_raw: u16,
    pub rows_valid: bool,
    pub sliced: bool,
    pub active: [u64; VEC_WORDS],
    pub bits: *mut u64,
    pub base_bits: *mut u64,
    pub rows: *mut u64,
}

/// Copies active rows of `bs` into `dst[0..VEC_WORDS]`, clearing trailing bits past `n_raw`.
/// Returns the number of 64-bit words covering `n_raw`.
///
/// # Safety
/// `dst` must point to at least `VEC_WORDS` writable `u64`s; `bs` must be valid.
pub unsafe extern "C" fn sift_batch_mask_copy(dst: *mut u64, bs: *const CSiftBatchSel) -> u32 {
    if dst.is_null() || bs.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `bs` is valid and `dst` holds `VEC_WORDS` writable u64s.
    // SAFETY: `dst` is valid for `VEC_WORDS` writable u64s.
    let (bs_ref, out) = unsafe { (&*bs, slice::from_raw_parts_mut(dst, VEC_WORDS)) };
    let n_raw = usize::from(bs_ref.n_raw).min(VEC_LEN);
    let words = n_raw.div_ceil(64);
    if words > 0 {
        out[..words].copy_from_slice(&bs_ref.mask[..words]);
        let rem = n_raw & 63;
        if rem != 0 {
            out[words - 1] &= (1u64 << rem) - 1;
        }
    }
    if words < VEC_WORDS {
        out[words..VEC_WORDS].fill(0);
    }
    words as u32
}

/// Allocates a `SiftFilterMasks` in host `MemoryContext` `cx` for `nfilters` clauses.
///
/// # Safety
/// `cx` must be null or a valid host `MemoryContext`. `0 <= nfilters <= 64`.
pub unsafe fn sift_fmasks_create(cx: *mut HostMemCtx, nfilters: c_int) -> *mut CSiftFilterMasks {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let nf = nfilters.clamp(0, PIVOT_MAX_FILTERS as c_int);
        let m =
            host_alloc_in(cx, size_of::<CSiftFilterMasks>(), 8, true).cast::<CSiftFilterMasks>();
        if m.is_null() {
            return ptr::null_mut();
        }
        let slots = usize::try_from(nf.max(1)).unwrap_or(1);
        let bits_bytes = size_of::<u64>() * VEC_WORDS * slots;
        let rows_bytes = size_of::<u64>() * VEC_LEN;
        let bits = host_alloc_in(cx, bits_bytes, 8, false).cast::<u64>();
        let rows = host_alloc_in(cx, rows_bytes, 8, false).cast::<u64>();
        if bits.is_null() || rows.is_null() {
            sift_pg_base::guard::free_opt(bits);
            sift_pg_base::guard::free_opt(rows);
            sift_host_free(m);

            return ptr::null_mut();
        }

        (*m).cx = cx;
        (*m).nfilters = nf;
        (*m).bits = bits;
        (*m).rows = rows;

        m
    }
}

/// Prepares `m` before C evaluates each `SiftPivotEval` callback (avoiding `longjmp` through Rust).
///
/// # Safety
/// `m` and `bs` must be valid pointers; `nfilters_out`, `active_out`, `bits_out` must be valid.
pub unsafe extern "C" fn sift_fmasks_eval_begin(
    m: *mut CSiftFilterMasks,
    bs: *const CSiftBatchSel,
    nfilters_out: *mut c_int,
    active_out: *mut *const u64,
    bits_out: *mut *mut u64,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if m.is_null() || bs.is_null() {
            return;
        }
        let fm = &mut *m;
        fm.n_raw = (*bs).n_raw;
        sift_batch_mask_copy(fm.active.as_mut_ptr(), bs);
        sift_pg_base::guard::write_opt(nfilters_out, fm.nfilters);
        if !active_out.is_null() {
            *active_out = fm.active.as_ptr();
        }
        sift_pg_base::guard::write_opt(bits_out, fm.bits);
    }
}

/// Marks `m` evaluated after C finishes running all `SiftPivotEval` callbacks.
///
/// # Safety
/// `m` must be a valid writable pointer.
pub unsafe extern "C" fn sift_fmasks_eval_end(m: *mut CSiftFilterMasks) {
    if m.is_null() {
        return;
    }
    // SAFETY: `m` is a valid writable pointer.
    let fm = unsafe { &mut *m };
    fm.sliced = false;
    fm.rows_valid = false;
}

/// Intersects previously evaluated clause bitmaps with a sub-selection `bs`.
///
/// # Safety
/// `m` and `bs` must be valid pointers.
pub unsafe extern "C" fn sift_fmasks_slice(m: *mut CSiftFilterMasks, bs: *const CSiftBatchSel) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if m.is_null() || bs.is_null() {
            return;
        }
        let fm = &mut *m;
        fm.n_raw = (*bs).n_raw;
        let words = sift_batch_mask_copy(fm.active.as_mut_ptr(), bs) as usize;
        let slots = usize::try_from(fm.nfilters.max(1)).unwrap_or(1);
        let total_words = VEC_WORDS * slots;
        if !fm.sliced {
            if fm.base_bits.is_null() {
                let nbytes = size_of::<u64>() * total_words;
                fm.base_bits = host_alloc_in(fm.cx, nbytes, 8, false).cast::<u64>();
                if fm.base_bits.is_null() {
                    return;
                }
            }

            ptr::copy_nonoverlapping(fm.bits, fm.base_bits, total_words);

            fm.sliced = true;
        }
        let nf = usize::try_from(fm.nfilters.max(0)).unwrap_or(0);
        for f in 0..nf {
            let off = f * VEC_WORDS;
            let (src, dst) = (
                slice::from_raw_parts(fm.base_bits.add(off), VEC_WORDS),
                slice::from_raw_parts_mut(fm.bits.add(off), VEC_WORDS),
            );
            for w in 0..words {
                dst[w] = src[w] & fm.active[w];
            }
            if words < VEC_WORDS {
                dst[words..VEC_WORDS].fill(0);
            }
        }
        fm.rows_valid = false;
    }
}

/// Returns the bitmap slice for clause `f`.
///
/// # Safety
/// `m` must be a valid pointer and `0 <= f < m.nfilters`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fmasks_bits(m: *const CSiftFilterMasks, f: c_int) -> *const u64 {
    if m.is_null() || f < 0 {
        return ptr::null();
    }
    // SAFETY: caller guarantees `m` is valid and `f` is in range.
    unsafe { (*m).bits.add((f as usize) * VEC_WORDS) }
}

/// Transposes clause bitmaps into per-row 64-bit masks using `sift_vec::pivot_transpose64`.
///
/// # Safety
/// `m` must be a valid writable pointer.
pub unsafe fn sift_fmasks_rows(m: *mut CSiftFilterMasks) -> *const u64 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if m.is_null() {
            return ptr::null();
        }
        let fm = &mut *m;
        if !fm.rows_valid {
            let n_raw = usize::from(fm.n_raw).min(VEC_LEN);
            let words = n_raw.div_ceil(64);
            let nf = usize::try_from(fm.nfilters.max(0)).unwrap_or(0);
            for w in 0..words {
                let mut blk = [0u64; 64];
                for (f, slot) in blk.iter_mut().enumerate().take(nf.min(64)) {
                    *slot = *fm.bits.add(f * VEC_WORDS + w);
                }
                pivot_transpose64(&mut blk);

                ptr::copy_nonoverlapping(blk.as_ptr(), fm.rows.add(w * 64), 64);
            }
            fm.rows_valid = true;
        }
        fm.rows
    }
}

/// Computes the union of rows matching any clause in `clauses` intersected with `bs`.
///
/// # Safety
/// `m`, `bs`, and `out` must be valid pointers.
pub unsafe fn sift_fmasks_union_rows(
    m: *const CSiftFilterMasks,
    clauses: u64,
    bs: *const CSiftBatchSel,
    out: *mut CSiftBatchSel,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if m.is_null() || bs.is_null() || out.is_null() {
            return;
        }
        let (bs_ref, dst) = (&*bs, &mut *out);
        let n_raw = usize::from(bs_ref.n_raw).min(VEC_LEN);
        let words = n_raw.div_ceil(64);
        dst.mask.fill(0);
        let mut c = clauses;
        while c != 0 {
            let f = c.trailing_zeros() as c_int;
            c &= c - 1;
            let bits = sift_fmasks_bits(m, f);
            if bits.is_null() {
                continue;
            }
            for w in 0..words {
                dst.mask[w] |= (*bits.add(w)) & bs_ref.mask[w];
            }
        }
        let mut active = 0u32;
        for w in 0..words {
            active += dst.mask[w].count_ones();
        }
        dst.n_active = active as u16;
        dst.n_raw = bs_ref.n_raw;
        dst.all_active = dst.n_active == dst.n_raw;
        dst.has_sel = false;
    }
}

/// Frees `SiftFilterMasks` and its host-allocated buffers.
///
/// # Safety
/// `m` must be null or a pointer returned by `sift_fmasks_create`.
pub unsafe extern "C" fn sift_fmasks_free(m: *mut CSiftFilterMasks) {
    if m.is_null() {
        return;
    }
    // SAFETY: `m` was allocated by `sift_fmasks_create` using `sift_host_alloc`.
    unsafe {
        for p in [
            (*m).bits.cast::<core::ffi::c_void>(),
            (*m).base_bits.cast::<core::ffi::c_void>(),
            (*m).rows.cast::<core::ffi::c_void>(),
            m.cast::<core::ffi::c_void>(),
        ] {
            sift_pg_base::guard::free_opt(p);
        }
    }
}
