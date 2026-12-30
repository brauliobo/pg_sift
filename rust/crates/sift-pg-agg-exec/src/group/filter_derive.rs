use crate::abi::agg::CSiftAggGroup;
use crate::abi::spec::CSiftAggCall;
use crate::abi::vec::CSiftBatchSel;
use crate::common::{spec_fvec, spec_nvec};
use crate::consts::SIFT_AGG_MAX_DERIVE;
use crate::filter::eval::{CSiftClause, sift_clause_eval};
use crate::filter::pivot::{
    sift_batch_mask_copy, sift_fmasks_bits, sift_fmasks_eval_begin, sift_fmasks_eval_end,
    sift_fmasks_free, sift_fmasks_slice,
};
pub use crate::host::sift_agg_vec_col;
use crate::host::{sift_agg_vec_fclause, sift_vn_prefix_of};
use crate::shared::exec_abi_vec::CSiftVec;
use core::ffi::c_void;
use core::ptr;
use sift_abi::handles::SiftAggGroup;
use sift_agg_group::filter::{CachedMaskMatch, bitmap_popcount, filter_mask_subset_consume};
use sift_pg_base::zero::FromZeros;
use sift_vec::VEC_WORDS;
pub unsafe fn group_derive_init(g_raw: *mut CSiftAggGroup) {
    unsafe {
        let (g, spec) = {
            let g = &mut *g_raw.cast::<CSiftAggGroup>();
            let spec = &*g.spec;
            (g, spec)
        };
        let nkeys = spec.nkeys as usize;
        let nderive = spec.nderive as usize;
        let nvec = spec_nvec(spec);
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
pub unsafe fn sift_agg_group_set_filter_all_true(g_raw: *mut CSiftAggGroup, mask: u64) {
    if !g_raw.is_null() {
        unsafe { (*g_raw.cast::<CSiftAggGroup>()).filter_all_true = mask };
    }
}
pub unsafe fn sift_agg_group_set_row_prepare(
    g_raw: *mut CSiftAggGroup,
    fn_ptr: *const c_void,
    arg: *mut c_void,
) {
    if g_raw.is_null() {
        return;
    }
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
    unsafe {
        if g.nfilters <= 0 {
            return;
        }
        let fmasks = g.fmasks;
        let clauses = g.clause.cast::<CSiftClause>();
        let fvec = spec_fvec(&*g.spec);
        let vecs = argvec.add(fvec as usize);
        let n_raw = u32::from((*bs).n_raw);
        let mut nf_out = 0i32;
        let mut active = ptr::null();
        let mut bits = ptr::null_mut();
        sift_fmasks_eval_begin(fmasks, bs, &mut nf_out, &mut active, &mut bits);
        for f in 0..(nf_out as usize) {
            let out = bits.add(f * VEC_WORDS);
            if ((mask >> f) & 1) == 0 {
                sift_pg_base::guard::opt_slice_mut(out, VEC_WORDS).fill(0);
            } else if ((all_true >> f) & 1) != 0 {
                sift_pg_base::guard::copy_opt(active, out, VEC_WORDS);
            } else {
                sift_clause_eval(clauses.add(f), vecs, n_raw, active, out);
            }
        }
        sift_fmasks_eval_end(fmasks);
    }
}
pub unsafe fn group_filter_eval(
    g_raw: *mut CSiftAggGroup,
    bs: *const CSiftBatchSel,
    argvec: *const *mut CSiftVec,
) {
    let g = unsafe { &mut *g_raw.cast::<CSiftAggGroup>() };
    let all_true = g.filter_all_true;
    unsafe { eval_filters_inner(g, bs, argvec, u64::MAX, all_true) };
}
pub unsafe fn group_filter_cache(g_raw: *mut CSiftAggGroup, bs: *const CSiftBatchSel) {
    let g = unsafe { &mut *g_raw.cast::<CSiftAggGroup>() };
    unsafe {
        g.filter_n_raw = (*bs).n_raw;
        sift_batch_mask_copy(g.filter_mask.as_mut_ptr(), bs);
    }
    g.filter_cached = true;
    g.filter_sliced = false;
}
pub unsafe extern "C" fn group_filter_invalidate(g_raw: *mut c_void) {
    if !g_raw.is_null() {
        unsafe { (*g_raw.cast::<CSiftAggGroup>()).filter_cached = false };
    }
}
pub unsafe extern "C" fn group_filter_use_mask(
    g_raw: *mut sift_abi::handles::SiftAggGroup,
    bs: *const CSiftBatchSel,
    argvec: *const *mut CSiftVec,
    fclause_mask: u64,
) {
    unsafe {
        let g = &mut *g_raw.cast::<CSiftAggGroup>();
        eval_filters_inner(g, bs, argvec, fclause_mask, 0);
        g.filter_cached = false;
    }
}
pub unsafe extern "C" fn group_filter_use(
    g_raw: *mut sift_abi::handles::SiftAggGroup,
    bs: *const CSiftBatchSel,
    argvec: *const *mut CSiftVec,
) {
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
        group_filter_eval(g_raw.cast(), bs, argvec);
    }
}
pub unsafe fn group_filter_take(
    g_raw: *const CSiftAggGroup,
    a_raw: *const CSiftAggCall,
    bs: *const CSiftBatchSel,
    n_out: &mut u16,
) -> *const u64 {
    unsafe {
        let fclause = (*a_raw.cast::<CSiftAggCall>()).fclause;
        if fclause == 0 {
            *n_out = (*bs).n_active;
            return (*bs).mask.as_ptr();
        }
        {
            let bits = sift_fmasks_bits((*g_raw.cast::<CSiftAggGroup>()).fmasks, fclause - 1);
            let words = usize::from((*bs).n_raw).div_ceil(64);
            *n_out = bitmap_popcount(crate::guard::opt_slice(bits, words));
            bits
        }
    }
}
pub unsafe fn group_filter_free(g_raw: *mut c_void) {
    unsafe {
        let g = &mut *g_raw.cast::<CSiftAggGroup>();
        if !g.fmasks.is_null() {
            sift_fmasks_free(g.fmasks);
        }
        g.fmasks = ptr::null_mut();
    }
}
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
    use crate::abi::pg_leaves::{c_try, invariant_check, mcxt_alloc};
    unsafe {
        let n = (*spec).nfilters;
        let clauses =
            mcxt_alloc(cx, n as usize * core::mem::size_of::<CSiftClause>())?.cast::<CSiftClause>();
        for (f, q) in crate::abi::pg_leaves::list_iter_ptr::<u8>((*spec).filter.cast())
            .take(n as usize)
            .enumerate()
        {
            let f = f as i32;
            let ok = c_try(|| {
                crate::host::sift_agg_clause_bind(
                    cx.cast(),
                    q.cast(),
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
pub unsafe fn group_filter_init(g_raw: *mut CSiftAggGroup) {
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
pub unsafe extern "C" fn sift_agg_derived_eval(dv: *mut CSiftAggDerived, bs: *const CSiftBatchSel) {
    use crate::shared::plan::consts::SVD_NUM_EXPR;
    use sift_pg_base::abi::consts::SVD_PG_EXPR;
    unsafe {
        let d = &*(*dv).d;
        if d.kind == SVD_PG_EXPR {
            crate::host::sift_agg_pgexpr_derive(
                (*dv).pg.cast(),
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
pub unsafe extern "C" fn sift_agg_derive_batch(
    g_raw: *mut SiftAggGroup,
    dv: *mut CSiftAggDerived,
    nd: core::ffi::c_int,
    bs: *const CSiftBatchSel,
    av: *const *mut CSiftVec,
) {
    use crate::filter::pivot::sift_fmasks_union_rows;
    unsafe {
        group_filter_invalidate(g_raw.cast());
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
        let Some(gr) = g else {
            return;
        };
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gr.cx);
        group_filter_eval(g_raw.cast(), bs, av);
        group_filter_cache(g_raw.cast(), &*bs);
        drop(_old_mcxt);
        for k in 0..(nd.max(0) as usize) {
            if gr.dclause[k] != 0 {
                let mut rows: CSiftBatchSel = FromZeros::new_zeroed();
                sift_fmasks_union_rows(gr.fmasks, gr.dclause[k], bs, &raw mut rows);
                sift_agg_derived_eval(dv.add(k), &raw const rows);
            }
        }
    }
}
