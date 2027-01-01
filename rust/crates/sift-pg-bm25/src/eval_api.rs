use crate::eval::bind_plan;
use crate::eval_abi::{
    CEvalLeaf, CEvalNode, CSharedBind, CSiftIndexState, CSiftMatchIter, CSiftPageMatch, CSiftPlan, CSiftQuery,
    CSiftTidBridge, EN_ALL, EN_AND, EN_LEAF, EN_NOT, EN_OR,
};
use crate::fielddl_api::{sift_seg_field_avgdl_ref, sift_seg_live_field_sums};
use crate::host::unwrap_or_raise;
use crate::iter::{iter_begin_rs, iter_next_rs};
use crate::kernels::{sift_kern_bm25_init, sift_kern_ub_weight};
use crate::liveness::seg_live_totals_rs;
use crate::seg_abi::{SIFT_MAX_FIELDS, seg_sr_release};
use crate::segment::seg_nfields_rs;
use crate::wbind::{export_bind, sift_shared_dir};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::SiftDirSnapshot;
use sift_abi::{HostMemCtx, HostRel};
use sift_pg_base::guard::opt_slice;
use sift_pg_core::sys::shm::bm25_eval_par::{CEstimate, sift_rs_eval_field_avgs, sift_rs_eval_leaf_prob};
#[cfg(feature = "host-pg")]
pub(crate) enum QuerySource<'a> {
    One(&'a [u8]),
    Any(Vec<&'a [u8]>),
}
use crate::dispatch::io::pg_dir_version;
/* ---- Eval public C-ABI entrypoints ---- */
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_iter_begin<'a>(plan: *mut CSiftPlan) -> *mut CSiftMatchIter<'a> {
    unsafe { unwrap_or_raise(iter_begin_rs(&mut *plan, false)) as *mut CSiftMatchIter<'a> }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_iter_next(it: *mut CSiftMatchIter<'_>, out: *mut CSiftPageMatch) -> bool {
    unsafe { unwrap_or_raise(iter_next_rs(&mut *it, &mut *out)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_state_open_dir(
    index: *mut HostRel,
    mcxt: *mut HostMemCtx,
    dir: *const SiftDirSnapshot,
) -> *mut CSiftIndexState {
    unsafe {
        unwrap_or_raise::<&mut CSiftIndexState, _>(crate::dispatch::eval::eval_state_open_dir(
            &*index,
            mcxt.as_ref(),
            dir.as_ref(),
        ))
    }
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
    unsafe { ptr::from_mut((*st_in).query(opt_slice(q.cast(), len.max(0) as usize))).cast() }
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
            opt_slice(queries.cast(), nqueries.max(0) as usize),
            flags,
            None,
            None,
        ))
    }
}
pub unsafe fn sift_plan_bind_bridge<'a>(
    state: &'a mut CSiftIndexState,
    queries: &[&CSiftQuery],
    flags: c_int,
    bridge: Option<&CSiftTidBridge>,
) -> Result<&'a mut CSiftPlan, sift_host::SiftError> {
    unsafe { bind_plan(state, queries, flags, None, bridge) }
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
            opt_slice(queries.cast(), nqueries.max(0) as usize),
            flags,
            shared.cast::<CSharedBind>().as_ref(),
            None,
        ))
    }
}
pub unsafe extern "C" fn sift_plan_export(p: *const CSiftPlan, len: *mut usize) -> *mut c_void {
    unsafe {
        let data = unwrap_or_raise(export_bind(&*(*(*p).st).dir, Some(&*p), &*crate::host::pg_mcxt_current()));
        *len = data.len();
        data.as_mut_ptr().cast()
    }
}
pub unsafe fn sift_dir_export<'a>(
    dir: &SiftDirSnapshot,
    context: &'a HostMemCtx,
) -> Result<&'a mut [core::mem::MaybeUninit<u8>], sift_host::SiftError> {
    unsafe { export_bind(dir, None, context) }
}
pub unsafe fn sift_index_dir_export<'a>(
    index: &HostRel,
    context: &'a HostMemCtx,
) -> Result<&'a mut [core::mem::MaybeUninit<u8>], sift_host::SiftError> {
    unsafe {
        let dir = crate::eval_abi::eval_dir_read(index)?;
        let result = sift_dir_export(dir, context);
        crate::host::pg_pfree(dir.as_ptr());
        result
    }
}
pub unsafe fn sift_state_open_shared<'a>(
    index: &'a HostRel,
    mcxt: Option<&'a HostMemCtx>,
    shared: Option<&CSharedBind>,
) -> &'a mut CSiftIndexState {
    unsafe {
        let dir = shared.map(|header| &*sift_shared_dir(ptr::from_ref(header).cast()));
        unwrap_or_raise(crate::dispatch::eval::eval_state_open_dir(index, mcxt, dir))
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
unsafe fn node_prob(p: &crate::views::Bm25PlanView<'_>, node: &CEvalNode, est: &mut CEstimate) -> f64 {
    unsafe {
        crate::host::unwrap_or_raise(crate::host::check_stack_err());
        let n = crate::views::EvalNodeView::from_ref(node);
        let children = n.children.iter().map(|&child| node_prob(p, &*child, est));
        match n.kind() {
            EN_ALL => 1.0,
            EN_LEAF => {
                let count = p.raw.segments.len();
                let leaf = crate::views::EvalLeafView::from_ref(&p.leaves[n.leaf()], count);
                let segments = (0..count).map(|i| leaf.seg_terms(i).iter().map(|t| t.info.ldf));
                sift_rs_eval_leaf_prob(
                    p.raw.stats.ndocs,
                    segments,
                    leaf.raw.tail_none,
                    leaf.raw.tail_postings,
                    leaf.raw.tail_terms,
                    est,
                )
            }
            EN_NOT => 1.0 - node_prob(p, &*n.children[0], est),
            EN_AND => children.product(),
            EN_OR => children.fold(0.0, |prob, next| 1.0 - (1.0 - prob) * (1.0 - next)),
            _ => 0.0,
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_dir_version(p: *const CSiftPlan) -> u32 {
    unsafe { pg_dir_version(&*(*(*p).st).dir) }
}
pub unsafe extern "C" fn sift_plan_docs(p: *const CSiftPlan) -> f64 {
    let mut e = CEstimate { postings: 0.0, terms: 0.0, range_terms: 0.0 };
    unsafe {
        let p = &*p;
        node_prob(&crate::views::Bm25PlanView::from_ref(p), &*p.root, &mut e) * p.stats.ndocs
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_est_postings(plan: *const CSiftPlan) -> f64 {
    let mut e = CEstimate { postings: 0.0, terms: 0.0, range_terms: 0.0 };
    unsafe {
        let p = &*plan;
        let _ = node_prob(&crate::views::Bm25PlanView::from_ref(p), &*p.root, &mut e);
    }
    e.postings
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_eval_estimate_src(
    index: &HostRel,
    sources: &[QuerySource<'_>],
) -> sift_bm25::estimate_cache::EstimateVal {
    use crate::consts::SIFT_BIND_CAPPED;
    use crate::eval::sift_state_close;
    use crate::host::{host_alloc_arr_checked, host_in_temp_mcxt};
    use sift_bm25::estimate_cache::EstimateVal;
    use sift_pg_base::guard::opt_slice_mut;
    unsafe {
        host_in_temp_mcxt(c"sift estimate", false, |cx| {
            let st = sift_state_open(index.as_ptr(), cx.as_ptr());
            let q = host_alloc_arr_checked::<*mut CSiftQuery>(Some(cx), sources.len(), false, false)
                .as_mut_ptr()
                .cast::<*mut CSiftQuery>();
            for (slot, src) in opt_slice_mut(q, sources.len()).iter_mut().zip(sources) {
                *slot = match src {
                    QuerySource::Any(texts) => ptr::from_mut((*st).query_any(texts)).cast(),
                    QuerySource::One(text) => ptr::from_mut((*st).query(text)).cast(),
                };
            }
            let p = &*sift_plan_bind(st, q, sources.len() as c_int, SIFT_BIND_CAPPED);
            let mut e = CEstimate { postings: 0.0, terms: 0.0, range_terms: 0.0 };
            let docs = node_prob(&crate::views::Bm25PlanView::from_ref(p), &*p.root, &mut e) * p.stats.ndocs;
            let estimate = EstimateVal {
                docs,
                postings: e.postings,
                terms: e.terms,
                range_terms: e.range_terms,
                ndocs: p.stats.ndocs,
            };
            sift_state_close(st);
            estimate
        })
    }
}
