//! Live C-ABI exports for `src/agg/group/int.h`, replacing `src/agg/group/filter.c` (181 LOC)
//! and `src/agg/group/derive.c` (81 LOC).

use crate::agg::exec::filter::pivot::{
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

use crate::agg::exec::abi::vec::{CSiftBatchSel, CSiftVec};
use crate::agg::exec::filter::eval::{CSiftClause, sift_clause_eval};

use crate::agg::exec::abi::agg::{CSiftAggCall, CSiftAggGroup};
use crate::agg::exec::{
    common::{spec_fvec, spec_nvec},
    consts::SIFT_AGG_MAX_DERIVE,
};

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

/// C-ABI mirror of `SiftAggDerived` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggDerived {
    pub d: *const crate::agg::exec::vexpr::expr_str::CSiftAggDerive,
    pub src: *const CSiftVec,
    pub cond: [*mut CSiftVec; 4],
    pub prefix: *const CSiftAggDerived,
    pub pg: *mut c_void,
    pub pgin: [*const CSiftVec; 256],
    pub out: crate::agg::exec::vexpr::expr_str::CSiftVxOut,
}

#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn group_filter_init(g_raw: *mut c_void) {
    use crate::agg::exec::abi::pg_leaves::{
        c_try, invariant_check, list_nth_ptr, mcxt_alloc, pwt_pg_entry,
    };
    use crate::agg::exec::filter::pivot::sift_fmasks_create;
    use crate::r3_apv_ffi::s1_exports::sift_agg_clause_bind;

    unsafe {
        pwt_pg_entry(|| {
            let g = &mut *g_raw.cast::<CSiftAggGroup>();
            let sp = &*g.spec.cast::<crate::agg::exec::abi::spec::CSiftAggSpec>();
            g.nfilters = sp.nfilters;
            if g.nfilters == 0 {
                return Ok(());
            }
            g.fmasks = c_try(|| sift_fmasks_create(g.cx, g.nfilters))?.cast();
            g.clause = mcxt_alloc(
                g.cx,
                (g.nfilters as usize) * core::mem::size_of::<CSiftClause>(),
            )?
            .cast();
            for f in 0..g.nfilters {
                let q = list_nth_ptr(sp.filter, f);
                let ok = c_try(|| {
                    sift_agg_clause_bind(
                        g.cx.cast(),
                        q,
                        g.spec.cast(),
                        g.clause.cast::<CSiftClause>().add(f as usize).cast(),
                    )
                })?;
                invariant_check(
                    ok,
                    "the FILTER clause of the aggregate scan is not compiled",
                )?;
            }
            group_derive_init(g_raw);
            Ok(())
        });
    }
}

#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_derived_eval(dv: *mut CSiftAggDerived, bs: *const CSiftBatchSel) {
    use crate::agg_plan_pl_rest_ffi::abi::{SVD_NUM_EXPR, SVD_PG_EXPR};

    unsafe {
        let d = &*(*dv).d;
        if d.kind == SVD_PG_EXPR {
            crate::r3_apv_ffi::s1_exports::sift_agg_pgexpr_derive(
                (*dv).pg,
                (*dv).pgin.as_ptr().cast(),
                bs.cast(),
                (&raw mut (*dv).out).cast(),
            );
        } else if d.kind == SVD_NUM_EXPR {
            let (pv, pn) = if (*dv).prefix.is_null() {
                (ptr::null(), 0)
            } else {
                (
                    (&raw const (*(*dv).prefix).out.vec).cast(),
                    (*(*(*dv).prefix).d).ncond,
                )
            };
            crate::r3_apv_ffi::s1_exports::sift_vn_derive(
                (*dv).d.cast(),
                (*dv).cond.as_ptr().cast(),
                pv,
                pn,
                bs.cast(),
                (&raw mut (*dv).out).cast(),
            );
        } else {
            crate::agg::exec::vexpr::expr_str::sift_vx_derive(
                (*dv).d,
                (*dv).src,
                (*dv).cond.as_ptr().cast(),
                bs,
                &raw mut (*dv).out,
            );
        }
    }
}

#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_derive_batch(
    g_raw: *mut c_void,
    dv: *mut CSiftAggDerived,
    nd: core::ffi::c_int,
    bs: *const CSiftBatchSel,
    av: *const *mut CSiftVec,
) {
    use crate::agg::exec::abi::pg_leaves::mcxt_switch;
    use crate::agg::exec::filter::pivot::sift_fmasks_union_rows;

    unsafe {
        group_filter_invalidate(g_raw);
        let g = if g_raw.is_null() {
            None
        } else {
            Some(&*g_raw.cast::<CSiftAggGroup>())
        };
        let mut later = false;
        for k in 0..(nd.max(0) as usize) {
            if let Some(gr) = g
                && gr.dclause[k] != 0
            {
                later = true;
            } else {
                sift_agg_derived_eval(dv.add(k), bs);
            }
        }
        if !later {
            return;
        }
        let gr = g.unwrap();
        let old = mcxt_switch(gr.cx);
        group_filter_eval(g_raw, bs, av);
        group_filter_cache(g_raw, bs);
        mcxt_switch(old);
        for k in 0..(nd.max(0) as usize) {
            if gr.dclause[k] != 0 {
                let mut rows: CSiftBatchSel = core::mem::zeroed();
                sift_fmasks_union_rows(gr.fmasks.cast(), gr.dclause[k], bs, &raw mut rows);
                sift_agg_derived_eval(dv.add(k), &raw const rows);
            }
        }
    }
}
