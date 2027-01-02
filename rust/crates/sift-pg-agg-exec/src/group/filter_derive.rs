use crate::abi::agg::CSiftAggGroup;
use crate::abi::spec::CSiftAggCall;
use crate::abi::vec::CSiftBatchSel;
use crate::consts::SIFT_AGG_MAX_DERIVE;
use crate::filter::eval::{CSiftClause, sift_clause_eval};
use crate::filter::pivot::sift_fmasks_free;
use crate::guard::opt_slice_mut;
pub use crate::host::sift_agg_vec_col;
use crate::host::{sift_agg_vec_fclause, sift_vn_prefix_of};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::views::SelView;
use core::ffi::c_void;
use core::ptr;
use sift_abi::handles::SiftAggGroup;
use sift_agg_group::filter::{CachedMaskMatch, bitmap_popcount, filter_mask_subset_consume};
use sift_pg_base::zero::FromZeros;
crate::pg_safe_fns! {
    pub group_derive_init(g: &mut CSiftAggGroup) => {
        let (g, spec) = {
            let spec = &*g.spec;
            (g, spec)
        };
        let nkeys = spec.keys.len();
        let nderive = spec.nderive as usize;
        let nvec = spec.vectors() as i32;
        let mut open = [false; SIFT_AGG_MAX_DERIVE];
        for i in 0..nkeys {
            let d = spec.keys[i].derive;
            if d > 0 {
                open[(d - 1) as usize] = true;
            }
        }
        for k in 0..nderive {
            for (j, open_j) in open.iter_mut().enumerate().take(k) {
                let is_pfx = sift_vn_prefix_of(ptr::from_ref(&spec.derive[j]), ptr::from_ref(&spec.derive[k]));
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
    };
}
pub fn sift_agg_group_set_filter_all_true(g: Option<&mut CSiftAggGroup>, mask: u64) {
    if let Some(g) = g {
        g.filter_all_true = mask;
    }
}
pub unsafe fn sift_agg_group_set_row_prepare(g: &mut CSiftAggGroup, fn_ptr: *const c_void, arg: *mut c_void) {
    g.row_prepare = fn_ptr;
    g.row_prepare_arg = arg;
}
unsafe fn eval_filters_inner(
    g: &mut CSiftAggGroup,
    bs: &CSiftBatchSel,
    argvec: *const *mut CSiftVec,
    mask: u64,
    all_true: u64,
) {
    unsafe {
        if g.nfilters <= 0 {
            return;
        }
        let fmasks = &mut *g.fmasks;
        let clauses = g.clause.cast::<CSiftClause>();
        let vecs = argvec.add((*g.spec).filter_vec());
        let n_raw = u32::from(bs.n_raw);
        let (active, filters) = fmasks.evaluate(bs);
        for (f, out) in filters.iter_mut().enumerate() {
            if ((mask >> f) & 1) == 0 {
                out.fill(0);
            } else if ((all_true >> f) & 1) != 0 {
                out.copy_from_slice(active);
            } else {
                sift_clause_eval(clauses.add(f), vecs, n_raw, active.as_ptr(), out.as_mut_ptr());
            }
        }
    }
}
pub unsafe fn group_filter_eval(g: &mut CSiftAggGroup, bs: &CSiftBatchSel, argvec: *const *mut CSiftVec) {
    let all_true = g.filter_all_true;
    unsafe { eval_filters_inner(g, bs, argvec, u64::MAX, all_true) };
}
pub fn group_filter_cache(g: &mut CSiftAggGroup, bs: &CSiftBatchSel) {
    g.filter_n_raw = bs.n_raw;
    SelView::new(bs).copy_mask_to(&mut g.filter_mask);
    g.filter_cached = true;
    g.filter_sliced = false;
}
pub fn group_filter_invalidate(g: Option<&mut CSiftAggGroup>) {
    if let Some(g) = g {
        g.filter_cached = false;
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
        eval_filters_inner(g, &*bs, argvec, fclause_mask, 0);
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
        let bs = &*bs;
        let (n_raw, bs_mask) = (bs.n_raw, &bs.mask);
        if g.filter_cached && n_raw == g.filter_n_raw {
            match filter_mask_subset_consume(n_raw, bs_mask, &mut g.filter_mask) {
                CachedMaskMatch::Miss => {}
                CachedMaskMatch::Exact { remaining_any } => {
                    if g.filter_sliced {
                        crate::common::pg_run_void(|| (*g.fmasks).slice(bs));
                        g.filter_sliced = true;
                    }
                    if !remaining_any {
                        g.filter_cached = false;
                    }
                    return;
                }
                CachedMaskMatch::Subset { remaining_any } => {
                    crate::common::pg_run_void(|| (*g.fmasks).slice(bs));
                    g.filter_sliced = true;
                    if !remaining_any {
                        g.filter_cached = false;
                    }
                    return;
                }
            }
        }
        g.filter_cached = false;
        group_filter_eval(g, bs, argvec);
    }
}
crate::pg_safe_fns! {
    pub group_filter_take(g: &CSiftAggGroup, a: &CSiftAggCall, bs: &CSiftBatchSel, n_out: &mut u16) -> *const u64 => {
        let fclause = a.fclause;
        if fclause == 0 {
            *n_out = bs.n_active;
            return bs.mask.as_ptr();
        }
        {
            let bits = (*g.fmasks).bits(fclause - 1);
            let words = usize::from(bs.n_raw).div_ceil(64);
            *n_out = bitmap_popcount(&bits[..words]);
            bits.as_ptr()
        }
    };
    pub group_filter_free(g: &mut CSiftAggGroup) => {
        if !g.fmasks.is_null() {
            sift_fmasks_free(g.fmasks);
        }
        g.fmasks = ptr::null_mut();
    };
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
        let n = (*spec).nfilters.max(0) as usize;
        let clauses = mcxt_alloc(&*cx, n * core::mem::size_of::<CSiftClause>())?.cast::<CSiftClause>();
        let clauses_s = opt_slice_mut(clauses.cast::<core::mem::MaybeUninit<CSiftClause>>(), n);
        for (dst, q) in clauses_s.iter_mut().zip(crate::abi::pg_leaves::list_iter_ptr::<u8>((*spec).filter.cast())) {
            let ok =
                c_try(|| crate::host::sift_agg_clause_bind(cx.cast(), q.cast(), spec.cast(), dst.as_mut_ptr().cast()))?;
            invariant_check(ok, message)?;
        }
        Ok(clauses)
    }
}
crate::pg_safe_fns! {
#[cfg(feature = "host-pg")]
    pub group_filter_init(g: &mut CSiftAggGroup) => {
    use crate::abi::pg_leaves::pwt_pg_entry;
    use crate::filter::pivot::sift_fmasks_create;
    {
        pwt_pg_entry(|| {
            let sp = &*g.spec;
            g.nfilters = sp.nfilters;
            if g.nfilters == 0 {
                return Ok(());
            }
            g.fmasks = sift_fmasks_create(g.cx, g.nfilters)?;
            g.clause = bind_filters(g.cx, g.spec, "the FILTER clause of the aggregate scan is not compiled")?.cast();
            group_derive_init(g);
            Ok(())
        });
    }
};
}
#[cfg(feature = "host-pg")]
pub extern "C" fn sift_agg_derived_eval(dv: &mut CSiftAggDerived, bs: &CSiftBatchSel) {
    use crate::shared::plan::consts::SVD_NUM_EXPR;
    use sift_pg_base::abi::consts::SVD_PG_EXPR;
    unsafe {
        let d = &*dv.d;
        if d.kind == SVD_PG_EXPR {
            crate::host::sift_agg_pgexpr_derive(
                dv.pg.cast(),
                dv.pgin.as_ptr().cast(),
                ptr::from_ref(bs).cast(),
                (&raw mut dv.out).cast(),
            );
        } else if d.kind == SVD_NUM_EXPR {
            let (pv, pn) = if dv.prefix.is_null() {
                (None, 0)
            } else {
                (Some(&*(&raw const (*dv.prefix).out.vec).cast()), (*(*dv.prefix).d).ncond)
            };
            let cond = dv.cond.map(|p| p.as_ref());
            crate::host::sift_vn_derive(
                &*dv.d.cast(),
                &cond,
                pv,
                pn,
                &*ptr::from_ref(bs).cast(),
                &mut *(&raw mut dv.out).cast(),
            );
        } else {
            crate::vexpr::expr_str::sift_vx_derive(dv.d, dv.src, dv.cond.as_ptr(), bs, &raw mut dv.out);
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
    unsafe {
        let mut g = g_raw.cast::<CSiftAggGroup>().as_mut();
        group_filter_invalidate(g.as_deref_mut());
        let dv_s = opt_slice_mut(dv, nd.max(0) as usize);
        let mut later = false;
        for (k, d) in dv_s.iter_mut().enumerate() {
            if let Some(gr) = g.as_deref()
                && gr.dclause[k] != 0
            {
                later = true;
            } else {
                sift_agg_derived_eval(d, &*bs);
            }
        }
        if !later {
            return;
        }
        let Some(gr) = g else {
            return;
        };
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gr.cx);
        group_filter_eval(gr, &*bs, av);
        group_filter_cache(gr, &*bs);
        drop(_old_mcxt);
        for (k, d) in dv_s.iter_mut().enumerate() {
            if gr.dclause[k] != 0 {
                let mut rows: CSiftBatchSel = FromZeros::new_zeroed();
                (*gr.fmasks).union_rows(gr.dclause[k], &*bs, &mut rows);
                sift_agg_derived_eval(d, &rows);
            }
        }
    }
}
