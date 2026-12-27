//! Live C-ABI exports for `src/agg/gen/gen.h`, replacing `src/agg/group/filter.c` (181 LOC)
//! and `src/agg/group/derive.c` (81 LOC).

use crate::filter::pivot::{
    sift_batch_mask_copy, sift_fmasks_bits, sift_fmasks_eval_begin, sift_fmasks_eval_end,
    sift_fmasks_free, sift_fmasks_slice,
};
pub use crate::host::sift_agg_vec_col;
use crate::host::sift_agg_vec_fclause;
use crate::host::sift_vn_prefix_of;
use core::ffi::c_void;
use core::ptr;
use core::slice;

use sift_agg_group::filter::{CachedMaskMatch, bitmap_popcount, filter_mask_subset_consume};
use sift_vec::VEC_WORDS;

use crate::abi::vec::CSiftBatchSel;
use crate::filter::eval::{CSiftClause, sift_clause_eval};
use crate::shared::exec_abi_vec::CSiftVec;

use crate::abi::agg::CSiftAggGroup;
use crate::abi::spec::CSiftAggCall;
use crate::common::{spec_fvec, spec_nvec};
use crate::consts::SIFT_AGG_MAX_DERIVE;

/// Initializes per-derived-column FILTER clause masks (`group_derive_init`).
///
/// # Safety
/// `g_raw` must be a valid `SiftAggGroup *`.
pub unsafe fn group_derive_init(g_raw: *mut c_void) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (g, spec) = {
            let g = &mut *g_raw.cast::<CSiftAggGroup>();
            let spec = &*g.spec;
            (g, spec)
        };
        let nkeys = spec.nkeys as usize;
        let nderive = spec.nderive as usize;
        let nvec = spec_nvec(g.spec.cast());
        let mut open = [false; SIFT_AGG_MAX_DERIVE];

        for i in 0..nkeys {
            let d = (*spec.key.add(i)).derive;
            if d > 0 {
                open[(d - 1) as usize] = true;
            }
        }
        for k in 0..nderive {
            for (j, open_j) in open.iter_mut().enumerate().take(k) {
                let is_pfx = sift_vn_prefix_of(
                    ptr::from_ref(&spec.derive[j]),
                    ptr::from_ref(&spec.derive[k]),
                );
                *open_j |= is_pfx;
            }
        }
        for v in 0..nvec {
            let c = sift_agg_vec_col(g.spec, v);
            let fc = sift_agg_vec_fclause(g.spec, v);
            if c.is_null() {
                continue;
            }
            let d = (*c).derive;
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
}

/// Sets the all-true FILTER clause bitmask (`sift_agg_group_set_filter_all_true`).
///
/// # Safety
/// `g_raw` must be null or a valid `SiftAggGroup *`.
pub unsafe fn sift_agg_group_set_filter_all_true(g_raw: *mut c_void, mask: u64) {
    if !g_raw.is_null() {
        // SAFETY: `g_raw` points to a valid `SiftAggGroup`.
        unsafe { (*g_raw.cast::<CSiftAggGroup>()).filter_all_true = mask };
    }
}

/// Sets the diverted-row prepare callback (`sift_agg_group_set_row_prepare`).
///
/// # Safety
/// `g_raw` must be null or a valid `SiftAggGroup *`.
pub unsafe fn sift_agg_group_set_row_prepare(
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if g.nfilters <= 0 {
            return;
        }
        let fmasks = g.fmasks;
        let clauses = g.clause.cast::<CSiftClause>();
        let fvec = spec_fvec(g.spec.cast());
        let vecs = argvec.add(fvec as usize);
        let n_raw = u32::from((*bs).n_raw);

        let mut nf_out = 0i32;
        let mut active = ptr::null();
        let mut bits = ptr::null_mut();
        sift_fmasks_eval_begin(fmasks, bs, &mut nf_out, &mut active, &mut bits);
        for f in 0..(nf_out as usize) {
            let out = bits.add(f * VEC_WORDS);
            if ((mask >> f) & 1) == 0 {
                ptr::write_bytes(out, 0, VEC_WORDS);
            } else if ((all_true >> f) & 1) != 0 {
                ptr::copy_nonoverlapping(active, out, VEC_WORDS);
            } else {
                sift_clause_eval(clauses.add(f), vecs, n_raw, active, out);
            }
        }
        sift_fmasks_eval_end(fmasks);
    }
}

/// Evaluates all FILTER clauses for the batch (`group_filter_eval`).
///
/// # Safety
/// `g_raw`, `bs`, and `argvec` must be valid pointers.
pub unsafe fn group_filter_eval(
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
pub unsafe fn group_filter_cache(g_raw: *mut c_void, bs: *const CSiftBatchSel) {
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let g = &mut *g_raw.cast::<CSiftAggGroup>();
        if g.nfilters == 0 {
            return;
        }
        let (n_raw, bs_mask) = ((*bs).n_raw, &(*bs).mask);
        if g.filter_cached && n_raw == g.filter_n_raw {
            match filter_mask_subset_consume(n_raw, bs_mask, &mut g.filter_mask) {
                CachedMaskMatch::Miss => {}
                CachedMaskMatch::Exact { remaining_any } => {
                    if g.filter_sliced {
                        sift_fmasks_slice(g.fmasks, bs);
                        g.filter_sliced = true;
                    }
                    if !remaining_any {
                        g.filter_cached = false;
                    }
                    return;
                }
                CachedMaskMatch::Subset { remaining_any } => {
                    sift_fmasks_slice(g.fmasks, bs);
                    g.filter_sliced = true;
                    if !remaining_any {
                        g.filter_cached = false;
                    }
                    return;
                }
            }
        }
        g.filter_cached = false;
        group_filter_eval(g_raw, bs, argvec);
    }
}

/// Returns the bitmap and row count for aggregate `a` (`group_filter_take`).
///
/// # Safety
/// `g_raw`, `a_raw`, `bs`, and `n_out` must be valid pointers.
pub unsafe fn group_filter_take(
    g_raw: *const c_void,
    a_raw: *const c_void,
    bs: *const CSiftBatchSel,
    n_out: &mut u16,
) -> *const u64 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let fclause = (*a_raw.cast::<CSiftAggCall>()).fclause;
        if fclause == 0 {
            *n_out = (*bs).n_active;
            return (*bs).mask.as_ptr();
        }
        {
            let bits = sift_fmasks_bits((*g_raw.cast::<CSiftAggGroup>()).fmasks, fclause - 1);
            let words = usize::from((*bs).n_raw).div_ceil(64);
            *n_out = bitmap_popcount(slice::from_raw_parts(bits, words));
            bits
        }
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
        unsafe { sift_fmasks_free(g.fmasks) };
    }
    g.fmasks = ptr::null_mut();
}

/// C-ABI mirror of `SiftAggDerived` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggDerived {
    pub d: *const crate::vexpr::expr_str::CSiftAggDerive,
    pub src: *const CSiftVec,
    pub cond: [*mut CSiftVec; 4],
    pub prefix: *const CSiftAggDerived,
    pub pg: *mut c_void,
    pub pgin: [*const CSiftVec; 256],
    pub out: crate::vexpr::expr_str::CSiftVxOut,
}

#[cfg(feature = "host-pg")]
pub(crate) unsafe fn bind_filters(
    cx: *mut sift_abi::HostMemCtx,
    spec: *const crate::abi::spec::CSiftAggSpec,
    message: &str,
) -> Result<*mut CSiftClause, sift_host::SiftError> {
    use crate::abi::pg_leaves::{c_try, invariant_check, list_nth_ptr, mcxt_alloc};
    unsafe {
        let n = (*spec).nfilters;
        let clauses =
            mcxt_alloc(cx, n as usize * core::mem::size_of::<CSiftClause>())?.cast::<CSiftClause>();
        for f in 0..n {
            let q = list_nth_ptr((*spec).filter.cast(), f);
            let ok = c_try(|| {
                crate::host::sift_agg_clause_bind(
                    cx.cast(),
                    q,
                    spec.cast(),
                    clauses.add(f as usize).cast(),
                )
            })?;
            invariant_check(ok, message)?;
        }
        Ok(clauses)
    }
}

#[cfg(feature = "host-pg")]
pub unsafe fn group_filter_init(g_raw: *mut c_void) {
    use crate::abi::pg_leaves::{c_try, pwt_pg_entry};
    use crate::filter::pivot::sift_fmasks_create;

    unsafe {
        pwt_pg_entry(|| {
            let g = &mut *g_raw.cast::<CSiftAggGroup>();
            let sp = &*g.spec;
            g.nfilters = sp.nfilters;
            if g.nfilters == 0 {
                return Ok(());
            }
            g.fmasks = c_try(|| sift_fmasks_create(g.cx, g.nfilters))?;
            g.clause = bind_filters(
                g.cx,
                g.spec,
                "the FILTER clause of the aggregate scan is not compiled",
            )?
            .cast();
            group_derive_init(g_raw);
            Ok(())
        });
    }
}

#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_derived_eval(dv: *mut CSiftAggDerived, bs: *const CSiftBatchSel) {
    use crate::shared::plan::consts::SVD_NUM_EXPR;
    use sift_pg_base::abi::consts::SVD_PG_EXPR;

    unsafe {
        let d = &*(*dv).d;
        if d.kind == SVD_PG_EXPR {
            crate::host::sift_agg_pgexpr_derive(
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
            crate::host::sift_vn_derive(
                (*dv).d.cast(),
                (*dv).cond.as_ptr().cast(),
                pv,
                pn,
                bs.cast(),
                (&raw mut (*dv).out).cast(),
            );
        } else {
            crate::vexpr::expr_str::sift_vx_derive(
                (*dv).d,
                (*dv).src,
                (*dv).cond.as_ptr(),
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
    use crate::abi::pg_leaves::mcxt_switch;
    use crate::filter::pivot::sift_fmasks_union_rows;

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
                sift_fmasks_union_rows(gr.fmasks, gr.dclause[k], bs, &raw mut rows);
                sift_agg_derived_eval(dv.add(k), &raw const rows);
            }
        }
    }
}
