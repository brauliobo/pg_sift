//! Live C-ABI exports for `src/agg/group/int.h`, replacing `src/agg/group/filter.c` (181 LOC)
//! and `src/agg/group/derive.c` (81 LOC).

use crate::agg_exec_f2_ffi::filter_pivot::{
    sift_batch_mask_copy, sift_fmasks_bits, sift_fmasks_eval_begin, sift_fmasks_eval_end,
    sift_fmasks_free, sift_fmasks_slice,
};
use crate::r3_apv_ffi::expr_num::sift_vn_prefix_of;
pub(crate) use crate::r3_apv_ffi::pipe_ffi::exports::sift_agg_vec_col;
use crate::r3_apv_ffi::pipe_ffi::exports::sift_agg_vec_fclause;
use core::ffi::c_void;
use core::ptr;
use core::slice;

use sift_agg_group::filter::{CachedMaskMatch, bitmap_popcount, filter_mask_subset_consume};
use sift_vec::VEC_WORDS;

use crate::agg_exec_f2_ffi::{CSiftBatchSel, CSiftVec};
use crate::flip5_agg_exec::filter_eval::{CSiftClause, sift_clause_eval};

use super::abi::{CSiftAggCall, CSiftAggGroup};
use super::{SIFT_AGG_MAX_DERIVE, spec_fvec, spec_nvec};

/// Initializes per-derived-column FILTER clause masks (`group_derive_init`).
///
/// # Safety
/// `g_raw` must be a valid `SiftAggGroup *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn group_derive_init(g_raw: *mut c_void) {
    // SAFETY: caller guarantees `g_raw` and `g->spec` are valid.
    let (g, spec) = unsafe {
        let g = &mut *g_raw.cast::<CSiftAggGroup>();
        let spec = &*g.spec;
        (g, spec)
    };
    let nkeys = spec.nkeys as usize;
    let nderive = spec.nderive as usize;
    // SAFETY: computes `sift_agg_spec_nvec(spec)`.
    let nvec = unsafe { spec_nvec(g.spec.cast()) };
    let mut open = [false; SIFT_AGG_MAX_DERIVE];

    for i in 0..nkeys {
        // SAFETY: `spec.key` covers `nkeys` entries.
        let d = unsafe { (*spec.key.add(i)).derive };
        if d > 0 {
            open[(d - 1) as usize] = true;
        }
    }
    for k in 0..nderive {
        for (j, open_j) in open.iter_mut().enumerate().take(k) {
            // SAFETY: passes pointers to `spec.derive[j]` and `spec.derive[k]`.
            let is_pfx = unsafe {
                sift_vn_prefix_of(
                    ptr::from_ref(&spec.derive[j]).cast(),
                    ptr::from_ref(&spec.derive[k]).cast(),
                )
            };
            *open_j |= is_pfx;
        }
    }
    for v in 0..nvec {
        // SAFETY: reads column and fclause for vector `v`.
        let c = unsafe { sift_agg_vec_col(g.spec.cast(), v) };
        // SAFETY: reads fclause for vector `v`.
        let fc = unsafe { sift_agg_vec_fclause(g.spec.cast(), v) };
        if c.is_null() {
            continue;
        }
        // SAFETY: `c` is non-null and valid.
        let d = unsafe { (*c).derive };
        if d <= 0 {
            continue;
        }
        let idx = (d - 1) as usize;
        if fc == 0 {
            open[idx] = true;
        } else {
            g.dclause[idx] |= 1u64 << (fc - 1);
        }
    }
    for (k, &is_open) in open.iter().enumerate().take(nderive) {
        if is_open {
            g.dclause[k] = 0;
        }
    }
}

/// Sets the all-true FILTER clause bitmask (`sift_agg_group_set_filter_all_true`).
///
/// # Safety
/// `g_raw` must be null or a valid `SiftAggGroup *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_set_filter_all_true(g_raw: *mut c_void, mask: u64) {
    if !g_raw.is_null() {
        // SAFETY: `g_raw` points to a valid `SiftAggGroup`.
        unsafe { (*g_raw.cast::<CSiftAggGroup>()).filter_all_true = mask };
    }
}

/// Sets the diverted-row prepare callback (`sift_agg_group_set_row_prepare`).
///
/// # Safety
/// `g_raw` must be null or a valid `SiftAggGroup *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_set_row_prepare(
    g_raw: *mut c_void,
    fn_ptr: *const c_void,
    arg: *mut c_void,
) {
    if g_raw.is_null() {
        return;
    }
    // SAFETY: `g_raw` points to a valid `SiftAggGroup`.
    let g = unsafe { &mut *g_raw.cast::<CSiftAggGroup>() };
    g.row_prepare = fn_ptr;
    g.row_prepare_arg = arg;
}

unsafe fn eval_filters_inner(
    g: &mut CSiftAggGroup,
    bs: *const CSiftBatchSel,
    argvec: *const *mut CSiftVec,
    mask: u64,
    all_true: u64,
) {
    if g.nfilters <= 0 {
        return;
    }
    let fmasks = g.fmasks;
    let clauses = g.clause.cast::<CSiftClause>();
    // SAFETY: `g.spec` is valid.
    let fvec = unsafe { spec_fvec(g.spec.cast()) };
    // SAFETY: `argvec + fvec` points to filter clause vectors.
    let vecs = unsafe { argvec.add(fvec as usize) };
    // SAFETY: `bs` is valid.
    let n_raw = u32::from(unsafe { (*bs).n_raw });

    let mut nf_out = 0i32;
    let mut active: *const u64 = ptr::null();
    let mut bits: *mut u64 = ptr::null_mut();
    // SAFETY: `sift_fmasks_eval_begin` is pure Rust in `agg_exec_f2_ffi`.
    unsafe { sift_fmasks_eval_begin(fmasks.cast(), bs, &mut nf_out, &mut active, &mut bits) };
    for f in 0..(nf_out as usize) {
        // SAFETY: `bits + f * VEC_WORDS` has `VEC_WORDS` writable `u64`s.
        let out = unsafe { bits.add(f * VEC_WORDS) };
        if ((mask >> f) & 1) == 0 {
            // SAFETY: zeroes `VEC_WORDS` `u64`s.
            unsafe { ptr::write_bytes(out, 0, VEC_WORDS) };
        } else if ((all_true >> f) & 1) != 0 {
            // SAFETY: copies `VEC_WORDS` `u64`s from `active`.
            unsafe { ptr::copy_nonoverlapping(active, out, VEC_WORDS) };
        } else {
            // SAFETY: `sift_clause_eval` is pure Rust in `flip5_agg_exec`.
            unsafe { sift_clause_eval(clauses.add(f), vecs, n_raw, active, out) };
        }
    }
    // SAFETY: finishes filter mask evaluation.
    unsafe { sift_fmasks_eval_end(fmasks.cast()) };
}

/// Evaluates all FILTER clauses for the batch (`group_filter_eval`).
///
/// # Safety
/// `g_raw`, `bs`, and `argvec` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn group_filter_eval(
    g_raw: *mut c_void,
    bs: *const CSiftBatchSel,
    argvec: *const *mut CSiftVec,
) {
    // SAFETY: caller guarantees `g_raw` points to a valid `SiftAggGroup`.
    let g = unsafe { &mut *g_raw.cast::<CSiftAggGroup>() };
    let all_true = g.filter_all_true;
    // SAFETY: evaluates clauses.
    unsafe { eval_filters_inner(g, bs, argvec, u64::MAX, all_true) };
}

/// Caches the pre-evaluated filter bitmaps for `bs` (`group_filter_cache`).
///
/// # Safety
/// `g_raw` and `bs` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn group_filter_cache(g_raw: *mut c_void, bs: *const CSiftBatchSel) {
    // SAFETY: caller guarantees `g_raw` and `bs` are valid.
    let g = unsafe { &mut *g_raw.cast::<CSiftAggGroup>() };
    // SAFETY: reads `bs->n_raw` and copies mask words into `g->filter_mask`.
    unsafe {
        g.filter_n_raw = (*bs).n_raw;
        sift_batch_mask_copy(g.filter_mask.as_mut_ptr(), bs);
    }
    g.filter_cached = true;
    g.filter_sliced = false;
}

/// Invalidates cached filter bitmaps (`group_filter_invalidate`).
///
/// # Safety
/// `g_raw` must be null or a valid `SiftAggGroup *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn group_filter_invalidate(g_raw: *mut c_void) {
    if !g_raw.is_null() {
        // SAFETY: `g_raw` points to a valid `SiftAggGroup`.
        unsafe { (*g_raw.cast::<CSiftAggGroup>()).filter_cached = false };
    }
}

/// Evaluates a masked subset of FILTER clauses (`group_filter_use_mask`).
///
/// # Safety
/// `g_raw`, `bs`, and `argvec` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn group_filter_use_mask(
    g_raw: *mut c_void,
    bs: *const CSiftBatchSel,
    argvec: *const *mut CSiftVec,
    fclause_mask: u64,
) {
    // SAFETY: caller guarantees `g_raw` points to a valid `SiftAggGroup`.
    let g = unsafe { &mut *g_raw.cast::<CSiftAggGroup>() };
    // SAFETY: evaluates masked clauses and clears `filter_cached`.
    unsafe { eval_filters_inner(g, bs, argvec, fclause_mask, 0) };
    g.filter_cached = false;
}

/// Reuses cached filter bitmaps when `bs` is a subset, otherwise evaluates (`group_filter_use`).
///
/// # Safety
/// `g_raw`, `bs`, and `argvec` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn group_filter_use(
    g_raw: *mut c_void,
    bs: *const CSiftBatchSel,
    argvec: *const *mut CSiftVec,
) {
    // SAFETY: caller guarantees `g_raw` and `bs` are valid.
    let g = unsafe { &mut *g_raw.cast::<CSiftAggGroup>() };
    if g.nfilters == 0 {
        return;
    }
    // SAFETY: reads `bs->n_raw` and `bs->mask`.
    let (n_raw, bs_mask) = unsafe { ((*bs).n_raw, &(*bs).mask) };
    if g.filter_cached && n_raw == g.filter_n_raw {
        match filter_mask_subset_consume(n_raw, bs_mask, &mut g.filter_mask) {
            CachedMaskMatch::Miss => {}
            CachedMaskMatch::Exact { remaining_any } => {
                if g.filter_sliced {
                    // SAFETY: slices filter masks in Rust.
                    unsafe { sift_fmasks_slice(g.fmasks.cast(), bs) };
                    g.filter_sliced = true;
                }
                if !remaining_any {
                    g.filter_cached = false;
                }
                return;
            }
            CachedMaskMatch::Subset { remaining_any } => {
                // SAFETY: slices filter masks in Rust.
                unsafe { sift_fmasks_slice(g.fmasks.cast(), bs) };
                g.filter_sliced = true;
                if !remaining_any {
                    g.filter_cached = false;
                }
                return;
            }
        }
    }
    g.filter_cached = false;
    // SAFETY: evaluates fresh filter bitmaps.
    unsafe { group_filter_eval(g_raw, bs, argvec) };
}

/// Returns the bitmap and row count for aggregate `a` (`group_filter_take`).
///
/// # Safety
/// `g_raw`, `a_raw`, `bs`, and `n_out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn group_filter_take(
    g_raw: *const c_void,
    a_raw: *const c_void,
    bs: *const CSiftBatchSel,
    n_out: *mut u16,
) -> *const u64 {
    // SAFETY: `a_raw` points to a valid `SiftAggCall`.
    let fclause = unsafe { (*a_raw.cast::<CSiftAggCall>()).fclause };
    if fclause == 0 {
        // SAFETY: `bs` and `n_out` are valid.
        unsafe {
            *n_out = (*bs).n_active;
            return (*bs).mask.as_ptr();
        }
    }
    // SAFETY: `g_raw` and `bs` are valid; `bits` covers `words` `u64`s.
    unsafe {
        let bits = sift_fmasks_bits((*g_raw.cast::<CSiftAggGroup>()).fmasks.cast(), fclause - 1);
        let words = usize::from((*bs).n_raw).div_ceil(64);
        *n_out = bitmap_popcount(slice::from_raw_parts(bits, words));
        bits
    }
}

/// Frees filter mask state (`group_filter_free`).
///
/// # Safety
/// `g_raw` must be a valid `SiftAggGroup *`.
pub unsafe extern "C" fn group_filter_free(g_raw: *mut c_void) {
    // SAFETY: caller guarantees `g_raw` points to a valid `SiftAggGroup`.
    let g = unsafe { &mut *g_raw.cast::<CSiftAggGroup>() };
    if !g.fmasks.is_null() {
        // SAFETY: frees `g.fmasks`.
        unsafe { sift_fmasks_free(g.fmasks.cast()) };
    }
    g.fmasks = ptr::null_mut();
}
