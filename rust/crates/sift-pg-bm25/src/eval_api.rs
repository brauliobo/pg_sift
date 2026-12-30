use crate::consts::SIFT_BIND_CAPPED;
use crate::count::{
    sift_rs_r3_eval_count_grouped, sift_rs_r3_eval_count_ranges, sift_rs_r3_eval_pages,
};
use crate::eval::{
    sift_rs_r3_plan_bind, sift_rs_r3_state_open_dir, sift_rs_r3_state_query, sift_state_close,
};
use crate::eval_abi::{
    CEvalLeaf, CEvalNode, CSharedBind, CSiftIndexState, CSiftMatchIter, CSiftPageMatch, CSiftPlan,
    CSiftQuery, CSiftTidBridge, EN_ALL, EN_AND, EN_LEAF, EN_NOT, EN_OR,
};
use crate::fielddl_api::{sift_seg_field_avgdl_ref, sift_seg_live_field_sums};
use crate::host::{
    host_alloc_arr_checked, host_in_temp_mcxt, pg_check_stack, pg_mcxt_current, pg_pfree,
};
use crate::iter::{sift_rs_r3_iter_begin, sift_rs_r3_iter_next};
use crate::kernels::{sift_kern_bm25_init, sift_kern_ub_weight};
use crate::liveness::seg_live_totals_rs;
use crate::query_api::checked_call;
use crate::seg_abi::{SIFT_MAX_FIELDS, seg_sr_release};
use crate::segment::seg_nfields_rs;
use crate::wbind::{
    sift_rs_r3_dir_export, sift_rs_r3_index_dir_export, sift_rs_r3_plan_export,
    sift_rs_r3_state_open_shared,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::SiftDirSnapshot;
use sift_abi::{HostMemCtx, HostRel};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_core::sys::shm::bm25_eval_par::{
    CEstimate, SiftRsEvalLeafProbArgs, sift_rs_eval_field_avgs, sift_rs_eval_leaf_prob,
};
/// C-ABI mirror of `SiftQuerySrc` in `src/bm25/runs.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftQuerySrc {
    pub texts: *mut *mut sift_abi::handles::Varlena,
    pub ntexts: c_int,
    pub any: bool,
}
/// C-ABI mirror of `SiftEstimate` in `src/bm25/runs.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftEstimate {
    pub docs: f64,
    pub postings: f64,
    pub terms: f64,
    pub range_terms: f64,
    pub ndocs: f64,
}
use crate::dispatch::io::pg_dir_version;
use crate::dispatch::pos_text_slice;
/* ---- Eval public C-ABI entrypoints ---- */
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_iter_begin(plan: *mut CSiftPlan) -> *mut CSiftMatchIter {
    let mut it = ptr::null_mut();
    unsafe { checked_call(|eb| sift_rs_r3_iter_begin(plan, false, &mut it, eb)) };
    it
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_iter_next(it: *mut CSiftMatchIter, out: *mut CSiftPageMatch) -> bool {
    let mut ok = false;
    unsafe { checked_call(|eb| sift_rs_r3_iter_next(&mut *it, out, &mut ok, eb)) };
    ok
}
pub unsafe extern "C" fn sift_eval_pages(
    plan: *mut CSiftPlan,
    vis: *mut c_void,
    verify: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut crate::seg_abi::CItemPointerData,
            bool,
            *mut *mut sift_abi::handles::Varlena,
        ) -> bool,
    >,
    arg: *mut c_void,
    fn_cb: Option<unsafe extern "C" fn(*mut c_void, u32, *const u64)>,
    fnarg: *mut c_void,
) -> i64 {
    let mut n = 0i64;
    unsafe {
        checked_call(|eb| {
            sift_rs_r3_eval_pages(
                plan,
                vis,
                verify,
                arg,
                fn_cb,
                None,
                fnarg,
                None,
                ptr::null_mut(),
                false,
                &mut n,
                eb,
            )
        })
    };
    n
}
pub unsafe fn sift_eval_pages_ranges(
    plan: *mut CSiftPlan,
    vis: *mut c_void,
    verify: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut crate::seg_abi::CItemPointerData,
            bool,
            *mut *mut sift_abi::handles::Varlena,
        ) -> bool,
    >,
    arg: *mut c_void,
    fn_cb: Option<unsafe extern "C" fn(*mut c_void, u32, *const u64) -> bool>,
    fnarg: *mut c_void,
    next: Option<unsafe extern "C" fn(*mut c_void, *mut u32, *mut u32) -> bool>,
    next_arg: *mut c_void,
) -> i64 {
    let mut n = 0i64;
    unsafe {
        checked_call(|eb| {
            sift_rs_r3_eval_pages(
                plan, vis, verify, arg, None, fn_cb, fnarg, next, next_arg, true, &mut n, eb,
            )
        })
    };
    n
}
pub unsafe extern "C" fn sift_eval_count_ranges(
    plan: *mut CSiftPlan,
    vis: *mut c_void,
    verify: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut crate::seg_abi::CItemPointerData,
            bool,
            *mut *mut sift_abi::handles::Varlena,
        ) -> bool,
    >,
    arg: *mut c_void,
    next: Option<unsafe extern "C" fn(*mut c_void, *mut u32, *mut u32) -> bool>,
    next_arg: *mut c_void,
) -> i64 {
    let mut n = 0i64;
    unsafe {
        checked_call(|eb| {
            sift_rs_r3_eval_count_ranges(plan, vis, verify, arg, next, next_arg, &mut n, eb)
        })
    };
    n
}
pub unsafe extern "C" fn sift_eval_count(
    plan: *mut CSiftPlan,
    vis: *mut c_void,
    verify: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut crate::seg_abi::CItemPointerData,
            bool,
            *mut *mut sift_abi::handles::Varlena,
        ) -> bool,
    >,
    arg: *mut c_void,
) -> i64 {
    unsafe { sift_eval_count_ranges(plan, vis, verify, arg, None, ptr::null_mut()) }
}
pub unsafe fn sift_eval_count_grouped(
    plan: *mut CSiftPlan,
    vis: *mut c_void,
    gcols: *const c_int,
    ngcols: c_int,
    verify: unsafe extern "C" fn(
        *mut c_void,
        *mut crate::seg_abi::CItemPointerData,
        bool,
        *mut *mut sift_abi::handles::Varlena,
        *mut i64,
        *mut u8,
    ) -> bool,
    arg: *mut c_void,
    gc: *mut c_void,
) -> i64 {
    let mut n = 0i64;
    unsafe {
        checked_call(|eb| {
            sift_rs_r3_eval_count_grouped(
                plan,
                vis,
                opt_slice(gcols, ngcols.max(0) as usize),
                ngcols,
                verify,
                arg,
                gc.cast(),
                &mut n,
                eb,
            )
        })
    };
    n
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_state_open_dir(
    index: *mut HostRel,
    mcxt: *mut HostMemCtx,
    dir: *const SiftDirSnapshot,
) -> *mut CSiftIndexState {
    let mut s = ptr::null_mut();
    unsafe { checked_call(|eb| sift_rs_r3_state_open_dir(index, mcxt, dir.cast(), &mut s, eb)) };
    s
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_state_open(
    index: *mut HostRel,
    mcxt: *mut HostMemCtx,
) -> *mut CSiftIndexState {
    unsafe { sift_state_open_dir(index, mcxt, ptr::null()) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_state_query(
    st_in: *mut CSiftIndexState,
    q: *const c_char,
    len: c_int,
) -> *mut CSiftQuery {
    let mut r = ptr::null_mut();
    unsafe { checked_call(|eb| sift_rs_r3_state_query(st_in, q, len, &mut r, eb)) };
    r
}
pub unsafe fn sift_state_query_any(
    st_in: *mut CSiftIndexState,
    texts: *const *mut c_void,
    n: c_int,
) -> *mut CSiftQuery {
    let mut r = ptr::null_mut();
    unsafe {
        checked_call(|eb| crate::eval_abi::eval_state_query_any(st_in, texts, n, &mut r, eb))
    };
    r
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_bind(
    st_in: *mut CSiftIndexState,
    queries: *mut *mut CSiftQuery,
    nqueries: c_int,
    flags: c_int,
) -> *mut CSiftPlan {
    let mut p = ptr::null_mut();
    unsafe {
        checked_call(|eb| {
            sift_rs_r3_plan_bind(
                st_in,
                queries,
                nqueries,
                flags,
                ptr::null(),
                ptr::null(),
                &mut p,
                eb,
            )
        })
    };
    p
}
pub unsafe fn sift_plan_bind_bridge(
    st_in: *mut CSiftIndexState,
    queries: *mut *mut CSiftQuery,
    nqueries: c_int,
    flags: c_int,
    bridge: *const CSiftTidBridge,
) -> *mut CSiftPlan {
    let mut p = ptr::null_mut();
    unsafe {
        checked_call(|eb| {
            sift_rs_r3_plan_bind(
                st_in,
                queries,
                nqueries,
                flags,
                ptr::null(),
                bridge,
                &mut p,
                eb,
            )
        })
    };
    p
}
pub unsafe extern "C" fn sift_plan_bind_shared(
    st_in: *mut CSiftIndexState,
    queries: *mut *mut CSiftQuery,
    nqueries: c_int,
    flags: c_int,
    shared: *const c_void,
) -> *mut CSiftPlan {
    let mut p = ptr::null_mut();
    unsafe {
        checked_call(|eb| {
            sift_rs_r3_plan_bind(
                st_in,
                queries,
                nqueries,
                flags,
                shared.cast(),
                ptr::null(),
                &mut p,
                eb,
            )
        })
    };
    p
}
pub unsafe extern "C" fn sift_plan_export(p: *const CSiftPlan, len: *mut usize) -> *mut c_void {
    let mut r = ptr::null_mut();
    unsafe { checked_call(|eb| sift_rs_r3_plan_export(p, len, &mut r, eb)) };
    r
}
pub unsafe fn sift_dir_export(dir: *const c_void, len: *mut usize) -> *mut c_void {
    let mut r = ptr::null_mut();
    unsafe { checked_call(|eb| sift_rs_r3_dir_export(dir, len, &mut r, eb)) };
    r
}
pub unsafe fn sift_index_dir_export(index: *mut HostRel, len: *mut usize) -> *mut c_void {
    let mut r = ptr::null_mut();
    unsafe { checked_call(|eb| sift_rs_r3_index_dir_export(index, len, &mut r, eb)) };
    r
}
pub unsafe fn sift_state_open_shared(
    index: *mut HostRel,
    mcxt: *mut HostMemCtx,
    shared: *const c_void,
) -> *mut CSiftIndexState {
    let mut s = ptr::null_mut();
    unsafe { checked_call(|eb| sift_rs_r3_state_open_shared(index, mcxt, shared, &mut s, eb)) };
    s
}
/* ---- Eval fields & probability estimation (`bm25/eval/fields.c`) ---- */
pub(crate) unsafe fn bind_field_totals_rs(
    p: *mut CSiftPlan,
    shared: *const CSharedBind,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let p = &mut *p;
        if !p.scoring || p.fmask == 0 {
            return Ok(());
        }
        if !shared.is_null() {
            let h = &*shared;
            p.seg_fdocs = h.seg_fdocs;
            p.seg_fsum = h.seg_fsum;
            return Ok(());
        }
        for &seg in opt_slice(p.seg, p.nsegs.max(0) as usize) {
            let nf = seg_nfields_rs(&mut *seg)?;
            if nf == 0 {
                seg_sr_release(&raw mut (&mut *seg).sr);
                continue;
            }
            let mut sums = [0u64; SIFT_MAX_FIELDS];
            let (mut n, mut sum_dl) = (0u64, 0u64);
            sift_seg_live_field_sums(seg, sums.as_mut_ptr());
            let res2 = seg_live_totals_rs(&mut *seg, &mut n, &mut sum_dl);
            seg_sr_release(&raw mut (&mut *seg).sr);
            res2?;
            p.seg_fdocs += n;
            for (f, &sum_f) in sums.iter().enumerate().take(nf as usize) {
                p.seg_fsum[f] += sum_f;
            }
        }
        Ok(())
    }
}
pub unsafe fn bind_field_params(p: *mut CSiftPlan, k1: f32, b: f32) {
    let mut avgs = [0.0f32; SIFT_MAX_FIELDS];
    unsafe {
        let p = &mut *p;
        p.fscored = sift_rs_eval_field_avgs(
            p.seg_fdocs,
            p.wbuf_fdocs,
            p.nfields,
            p.seg_fsum.as_ptr(),
            p.wbuf_fsum.as_ptr(),
            avgs.as_mut_ptr(),
        );
        for (f, &avg) in avgs.iter().enumerate().take(p.nfields as usize) {
            if ((p.fmask >> f) & 1) != 0 {
                sift_kern_bm25_init(&raw mut p.bmf[f], k1, b, avg);
            }
        }
    }
}
pub unsafe fn sift_leaf_ub_weight(
    p: *const CSiftPlan,
    l: *const CEvalLeaf,
    s: c_int,
    weight: f32,
) -> f32 {
    unsafe {
        let p = &*p;
        let l = &*l;
        let seg = opt_slice(p.seg, p.nsegs.max(0) as usize)[s as usize];
        let mut avg = p.stats.avgdl;
        let mut ref_v = f64::from((&*(&*seg).hdr).avgdl_ref);
        if l.field != 0 {
            let nf = crate::host::unwrap_or_raise(seg_nfields_rs(&mut *seg));
            if nf >= c_int::from(l.field) {
                let fi = usize::from(l.field) - 1;
                avg = f64::from(p.bmf[fi].avgdl);
                ref_v = f64::from(sift_seg_field_avgdl_ref(seg, fi as c_int));
            }
        }
        sift_kern_ub_weight(
            weight,
            avg,
            if ref_v > 0.0 { ref_v } else { 1.0 },
            p.nleaves,
        )
    }
}
unsafe fn leaf_prob(p: &CSiftPlan, l: &CEvalLeaf, est: *mut CEstimate) -> f64 {
    unsafe {
        let nsegs = p.nsegs.max(0) as usize;
        let nterms = opt_slice(l.nterms, nsegs);
        let terms_arr = opt_slice(l.terms, nsegs);
        let total: usize = nterms.iter().map(|&nt| nt as usize).sum();
        let mut stack_ldfs = [0u32; 64];
        let mut heap_raw: *mut u32 = ptr::null_mut();
        let ldfs = if total <= 64 {
            stack_ldfs.as_mut_ptr()
        } else {
            heap_raw = host_alloc_arr_checked::<u32>(pg_mcxt_current(), total, false, false);
            heap_raw
        };
        let ldfs_sl = opt_slice_mut(ldfs, total);
        let mut off = 0usize;
        for (&nt, &t_ptr) in nterms.iter().zip(terms_arr.iter()) {
            for t in opt_slice(t_ptr, nt as usize) {
                ldfs_sl[off] = t.info.ldf;
                off += 1;
            }
        }
        let res = sift_rs_eval_leaf_prob(SiftRsEvalLeafProbArgs {
            ndocs: p.stats.ndocs,
            seg_nterms: nterms,
            _nsegs: p.nsegs,
            ldfs,
            tail_none: l.tail_none,
            tail_postings: l.tail_postings,
            tail_terms: l.tail_terms,
            est,
        });
        if !heap_raw.is_null() {
            pg_pfree(heap_raw);
        }
        res
    }
}
unsafe fn node_prob(p: &CSiftPlan, n: &CEvalNode, est: *mut CEstimate) -> f64 {
    unsafe {
        checked_call(|eb| pg_check_stack(eb));
        match n.kind {
            EN_ALL => 1.0,
            EN_LEAF => leaf_prob(
                p,
                &opt_slice(p.leaves, p.nleaves.max(0) as usize)[n.leaf as usize],
                est,
            ),
            EN_NOT => 1.0 - node_prob(p, &*(*n.child), est),
            EN_AND => {
                let mut prob = 1.0;
                for &ch in opt_slice(n.child, n.nchild.max(0) as usize) {
                    prob *= node_prob(p, &*ch, est);
                }
                prob
            }
            EN_OR => {
                let mut prob = 0.0;
                for &ch in opt_slice(n.child, n.nchild.max(0) as usize) {
                    prob = 1.0 - (1.0 - prob) * (1.0 - node_prob(p, &*ch, est));
                }
                prob
            }
            _ => 0.0,
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_dir_version(p: *const CSiftPlan) -> u32 {
    unsafe { pg_dir_version((&*(&*p).st).dir) }
}
pub unsafe extern "C" fn sift_plan_docs(p: *const CSiftPlan) -> f64 {
    let mut e = CEstimate {
        postings: 0.0,
        terms: 0.0,
        range_terms: 0.0,
    };
    unsafe {
        let p = &*p;
        node_prob(p, &*p.root, &mut e) * p.stats.ndocs
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_est_postings(plan: *const CSiftPlan) -> f64 {
    let mut e = CEstimate {
        postings: 0.0,
        terms: 0.0,
        range_terms: 0.0,
    };
    unsafe {
        let p = &*plan;
        let _ = node_prob(p, &*p.root, &mut e);
    }
    e.postings
}
pub unsafe fn sift_eval_estimate_src(
    index: *mut HostRel,
    srcs: *const CSiftQuerySrc,
    nqueries: c_int,
    est: *mut CSiftEstimate,
) {
    unsafe {
        host_in_temp_mcxt(c"sift estimate", false, |cx, _eb| {
            let st = sift_state_open(index, cx.cast());
            let nq = nqueries.max(0) as usize;
            let q = host_alloc_arr_checked::<*mut CSiftQuery>(cx.cast(), nq, false, false);
            let q_sl = opt_slice_mut(q, nq);
            for (slot, src) in q_sl.iter_mut().zip(opt_slice(srcs, nq).iter()) {
                *slot = if src.any {
                    sift_state_query_any(st, src.texts.cast(), src.ntexts)
                } else {
                    let mut ptr_c = ptr::null();
                    let mut len_c: c_int = 0;
                    pos_text_slice(*src.texts, &mut ptr_c, &mut len_c);
                    sift_state_query(st, ptr_c, len_c)
                };
            }
            let p = &*sift_plan_bind(st, q, nqueries, SIFT_BIND_CAPPED);
            let mut e = CEstimate {
                postings: 0.0,
                terms: 0.0,
                range_terms: 0.0,
            };
            let est_ref = &mut *est;
            est_ref.docs = node_prob(p, &*p.root, &mut e) * p.stats.ndocs;
            est_ref.postings = e.postings;
            est_ref.terms = e.terms;
            est_ref.range_terms = e.range_terms;
            est_ref.ndocs = p.stats.ndocs;
            sift_state_close(st);
        });
    }
}
