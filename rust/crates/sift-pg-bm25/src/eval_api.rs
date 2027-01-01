use crate::consts::SIFT_BIND_CAPPED;
use crate::eval::{bind_plan, sift_state_close};
use crate::eval_abi::{
    CEvalLeaf, CEvalNode, CSharedBind, CSiftIndexState, CSiftMatchIter, CSiftPageMatch, CSiftPlan, CSiftQuery,
    CSiftTidBridge, EN_ALL, EN_AND, EN_LEAF, EN_NOT, EN_OR,
};
use crate::fielddl_api::{sift_seg_field_avgdl_ref, sift_seg_live_field_sums};
use crate::host::unwrap_or_raise;
use crate::host::{host_alloc_arr_checked, host_in_temp_mcxt, pg_check_stack};
use crate::iter::{iter_begin_rs, iter_next_rs};
use crate::kernels::{sift_kern_bm25_init, sift_kern_ub_weight};
use crate::liveness::seg_live_totals_rs;
use crate::query_api::checked_call;
use crate::seg_abi::{SIFT_MAX_FIELDS, seg_sr_release};
use crate::segment::seg_nfields_rs;
use crate::wbind::{export_bind, sift_shared_dir};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::SiftDirSnapshot;
use sift_abi::{HostMemCtx, HostRel};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_core::sys::shm::bm25_eval_par::{CEstimate, sift_rs_eval_field_avgs, sift_rs_eval_leaf_prob};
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
    unsafe { unwrap_or_raise(iter_begin_rs(plan, false)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_iter_next(it: *mut CSiftMatchIter, out: *mut CSiftPageMatch) -> bool {
    unsafe { unwrap_or_raise(iter_next_rs(&mut *it, &mut *out)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_state_open_dir(
    index: *mut HostRel,
    mcxt: *mut HostMemCtx,
    dir: *const SiftDirSnapshot,
) -> *mut CSiftIndexState {
    unsafe { unwrap_or_raise(crate::dispatch::eval::eval_state_open_dir_raw(&*index, mcxt.as_ref(), dir.cast())) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_state_open(index: *mut HostRel, mcxt: *mut HostMemCtx) -> *mut CSiftIndexState {
    unsafe { sift_state_open_dir(index, mcxt, ptr::null()) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_state_query(
    st_in: *mut CSiftIndexState,
    q: *const c_char,
    len: c_int,
) -> *mut CSiftQuery {
    unsafe { crate::eval_abi::eval_state_query(&*st_in, q, len) }
}
pub unsafe fn sift_state_query_any(
    st_in: *mut CSiftIndexState,
    texts: *const *mut c_void,
    n: c_int,
) -> *mut CSiftQuery {
    crate::host::unwrap_or_raise(unsafe { crate::eval_abi::eval_state_query_any(st_in, texts, n) })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_bind(
    st_in: *mut CSiftIndexState,
    queries: *mut *mut CSiftQuery,
    nqueries: c_int,
    flags: c_int,
) -> *mut CSiftPlan {
    unsafe {
        unwrap_or_raise::<&mut CSiftPlan, _>(bind_plan(
            &mut *st_in,
            opt_slice(queries, nqueries.max(0) as usize),
            flags,
            None,
            None,
        ))
    }
}
pub unsafe fn sift_plan_bind_bridge(
    st_in: *mut CSiftIndexState,
    queries: *mut *mut CSiftQuery,
    nqueries: c_int,
    flags: c_int,
    bridge: *const CSiftTidBridge,
) -> *mut CSiftPlan {
    unsafe {
        unwrap_or_raise::<&mut CSiftPlan, _>(bind_plan(
            &mut *st_in,
            opt_slice(queries, nqueries.max(0) as usize),
            flags,
            None,
            bridge.as_ref(),
        ))
    }
}
pub unsafe extern "C" fn sift_plan_bind_shared(
    st_in: *mut CSiftIndexState,
    queries: *mut *mut CSiftQuery,
    nqueries: c_int,
    flags: c_int,
    shared: *const c_void,
) -> *mut CSiftPlan {
    unsafe {
        unwrap_or_raise::<&mut CSiftPlan, _>(bind_plan(
            &mut *st_in,
            opt_slice(queries, nqueries.max(0) as usize),
            flags,
            shared.cast::<CSharedBind>().as_ref(),
            None,
        ))
    }
}
pub unsafe extern "C" fn sift_plan_export(p: *const CSiftPlan, len: *mut usize) -> *mut c_void {
    unsafe { unwrap_or_raise(export_bind((*(*p).st).dir, Some(&*p), &mut *len)) }
}
pub unsafe fn sift_dir_export(dir: *const c_void, len: *mut usize) -> *mut c_void {
    unsafe { unwrap_or_raise(export_bind(dir, None, &mut *len)) }
}
pub unsafe fn sift_index_dir_export(index: &HostRel, len: *mut usize) -> *mut c_void {
    unsafe {
        let dir = unwrap_or_raise(crate::eval_abi::eval_dir_read(index));
        let result = export_bind(dir, None, &mut *len);
        crate::host::pg_pfree(dir);
        unwrap_or_raise(result)
    }
}
pub unsafe fn sift_state_open_shared(
    index: *mut HostRel,
    mcxt: Option<&HostMemCtx>,
    shared: *const c_void,
) -> *mut CSiftIndexState {
    unsafe {
        let dir = if shared.is_null() { ptr::null() } else { sift_shared_dir(shared) };
        unwrap_or_raise(crate::dispatch::eval::eval_state_open_dir_raw(&*index, mcxt, dir.cast()))
    }
}
/* ---- Eval fields & probability estimation (`bm25/eval/fields.c`) ---- */
pub(crate) unsafe fn bind_field_totals_rs(
    p: &mut CSiftPlan,
    shared: Option<&CSharedBind>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let p = &mut *p;
        if !p.scoring || p.fmask == 0 {
            return Ok(());
        }
        if let Some(h) = shared {
            p.seg_fdocs = h.seg_fdocs;
            p.seg_fsum = h.seg_fsum;
            return Ok(());
        }
        for seg in p.segments.iter_mut() {
            let nf = seg_nfields_rs(seg)?;
            if nf == 0 {
                seg_sr_release(&mut seg.sr);
                continue;
            }
            let mut sums = [0u64; SIFT_MAX_FIELDS];
            sift_seg_live_field_sums(seg, &mut sums);
            let res2 = seg_live_totals_rs(seg);
            seg_sr_release(&mut seg.sr);
            let (n, _) = res2?;
            p.seg_fdocs += n;
            for (f, &sum_f) in sums.iter().enumerate().take(nf as usize) {
                p.seg_fsum[f] += sum_f;
            }
        }
        Ok(())
    }
}
pub unsafe fn bind_field_params(p: &mut CSiftPlan, k1: f32, b: f32) {
    unsafe {
        let (scored, avgs) = sift_rs_eval_field_avgs(p.seg_fdocs, p.wbuf_fdocs, &p.seg_fsum, &p.wbuf_fsum);
        p.fscored = scored;
        for (f, &avg) in avgs.iter().enumerate().take(p.nfields as usize) {
            if ((p.fmask >> f) & 1) != 0 {
                sift_kern_bm25_init(&raw mut p.bmf[f], k1, b, avg);
            }
        }
    }
}
pub unsafe fn sift_leaf_ub_weight(p: &mut CSiftPlan, l: &CEvalLeaf, s: c_int, weight: f32) -> f32 {
    unsafe {
        let seg = p.segments.get_mut(s as usize);
        let mut avg = p.stats.avgdl;
        let mut ref_v = f64::from(seg.header().avgdl_ref);
        if l.field != 0 {
            let nf = crate::host::unwrap_or_raise(seg_nfields_rs(seg));
            if nf >= c_int::from(l.field) {
                let fi = usize::from(l.field) - 1;
                avg = f64::from(p.bmf[fi].avgdl);
                ref_v = f64::from(sift_seg_field_avgdl_ref(seg, fi as c_int));
            }
        }
        sift_kern_ub_weight(weight, avg, if ref_v > 0.0 { ref_v } else { 1.0 }, p.nleaves)
    }
}
unsafe fn leaf_prob(p: &CSiftPlan, l: &CEvalLeaf, est: &mut CEstimate) -> f64 {
    unsafe {
        let nsegs = p.segments.len();
        let nterms = opt_slice(l.nterms, nsegs);
        let terms_arr = opt_slice(l.terms, nsegs);
        let segments = nterms
            .iter()
            .zip(terms_arr)
            .map(|(&n, &terms)| opt_slice(terms, n.max(0) as usize).iter().map(|t| t.info.ldf));
        sift_rs_eval_leaf_prob(p.stats.ndocs, segments, l.tail_none, l.tail_postings, l.tail_terms, est)
    }
}
unsafe fn node_prob(p: &CSiftPlan, n: &CEvalNode, est: &mut CEstimate) -> f64 {
    unsafe {
        checked_call(|eb| pg_check_stack(eb));
        match n.kind {
            EN_ALL => 1.0,
            EN_LEAF => leaf_prob(p, &opt_slice(p.leaves, p.nleaves.max(0) as usize)[n.leaf as usize], est),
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
    let mut e = CEstimate { postings: 0.0, terms: 0.0, range_terms: 0.0 };
    unsafe {
        let p = &*p;
        node_prob(p, &*p.root, &mut e) * p.stats.ndocs
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_est_postings(plan: *const CSiftPlan) -> f64 {
    let mut e = CEstimate { postings: 0.0, terms: 0.0, range_terms: 0.0 };
    unsafe {
        let p = &*plan;
        let _ = node_prob(p, &*p.root, &mut e);
    }
    e.postings
}
pub unsafe fn sift_eval_estimate_src(
    index: &HostRel,
    srcs: *const CSiftQuerySrc,
    nqueries: c_int,
    est: *mut CSiftEstimate,
) {
    unsafe {
        host_in_temp_mcxt(c"sift estimate", false, |cx| {
            let st = sift_state_open(index.as_ptr(), cx.as_ptr());
            let nq = nqueries.max(0) as usize;
            let q = host_alloc_arr_checked::<*mut CSiftQuery>(Some(cx), nq, false, false);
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
            let mut e = CEstimate { postings: 0.0, terms: 0.0, range_terms: 0.0 };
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
