use crate::eval_abi::{
    CEvalLeaf, CLeafTerm, CSharedBind, CSharedHit, CSiftPlan, CTopTerms, CWbufTermEnt, eval_dir_bytes, eval_index_k1_b,
};
use crate::host::alloc_typed;
use crate::kernels::{sift_kern_bm25_init, sift_kern_idf, sift_kern_term_weight};
use crate::tail::{tail_top_install_rs, tail_wbuf_terms_rs, tail_weigh_top_rs, tail_wide_blended_df_rs};
use crate::views::{Bm25PlanView, EvalLeafView, WbufTfsView, leaf_term_bytes};
use core::ffi::c_int;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::handles::SiftDirSnapshot;

use sift_bm25::rank::leaf_blended_df;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
fn weigh_leaf(p: &mut CSiftPlan, leaf_idx: usize) -> Result<(), SiftError> {
    unsafe {
        let l_ptr = p.leaves.add(leaf_idx);
        let l = &mut *l_ptr;
        let mut tt = CTopTerms { e: 0, n: 0, t: ptr::null_mut() };
        let mut all_ptr: *mut *mut CLeafTerm = ptr::null_mut();
        let mut n_all = 0usize;
        let df_blend = if !l.wide.is_null() {
            if !l.deferred {
                tail_wide_blended_df_rs(p, l, None, None)?
            } else {
                let mut warm_df = 0.0f64;
                if crate::wmemo_prefix_api::sift_wide_memo_warm(p, l, &mut warm_df) {
                    warm_df
                } else {
                    let mut nterms = 0u64;
                    let df = tail_weigh_top_rs(p, l, &mut tt, Some(&mut nterms))?;
                    crate::wmemo_prefix_api::sift_wide_memo_store(
                        p,
                        l,
                        df,
                        opt_slice(l.all_mb, p.segments.len()),
                        nterms,
                    );
                    df
                }
            }
        } else {
            let nsegs = p.segments.len();
            let lv = EvalLeafView::from_ref(l, nsegs);
            let seg_n = lv.total_seg_terms();
            let wb_n = l.wbuf_terms().map_or(0, std::collections::HashMap::len);
            let total = (seg_n + wb_n).max(1);
            all_ptr = alloc_typed::<*mut CLeafTerm>(p.mcxt.as_ref(), total, false, true)?
                .as_mut_ptr()
                .cast::<*mut CLeafTerm>();
            let all_slice = opt_slice_mut(all_ptr, total);
            let mut idx = 0usize;
            for (&nt_raw, &ts) in lv.nterms.iter().zip(lv.terms.iter()) {
                let nt = nt_raw.max(0) as usize;
                for t in opt_slice_mut(ts, nt) {
                    all_slice[idx] = ptr::from_mut(t);
                    idx += 1;
                }
            }
            idx += tail_wbuf_terms_rs(l, opt_slice_mut(all_slice[idx..].as_mut_ptr().cast(), total - idx))?;
            n_all = idx;
            let all_slice = &mut all_slice[..n_all];
            sift_host::sort::sort_by(all_slice, &mut |&a, &b| leaf_term_bytes(&*a).cmp(leaf_term_bytes(&*b)));
            let ldf: Vec<f64> = all_slice
                .chunk_by(|&a, &b| leaf_term_bytes(&*a) == leaf_term_bytes(&*b))
                .filter_map(|grp| {
                    let df: f64 = grp.iter().map(|&t| f64::from((*t).info.ldf)).sum();
                    (df > 0.0).then_some(df)
                })
                .collect();
            leaf_blended_df(p.stats.ndocs, &ldf)
        };
        let w = sift_kern_term_weight((*l.node).boost, sift_kern_idf(p.stats.ndocs, df_blend), p.bm.k1);
        if !l.wide.is_null() {
            let t = alloc_typed::<CLeafTerm>(p.mcxt.as_ref(), 1, true, false)?.as_mut_ptr().cast::<CLeafTerm>();
            (*t).term = l.wide;
            (*t).len = l.widelen;
            (*t).w = w;
            l.wide_w = w;
            if l.deferred {
                if !l.warm {
                    tail_top_install_rs(p, l, &mut tt, w)?;
                }
            } else {
                let nsegs = p.segments.len();
                for (&nt, &ts) in opt_slice(l.nterms, nsegs).iter().zip(opt_slice(l.terms, nsegs)) {
                    if nt > 0 {
                        (*ts).w = w;
                    }
                }
            }
            l.uniq =
                alloc_typed::<*mut CLeafTerm>(p.mcxt.as_ref(), 1, false, false)?.as_mut_ptr().cast::<*mut CLeafTerm>();
            *l.uniq = t;
            l.nuniq = 1;
            return Ok(());
        }
        l.uniq = all_ptr;
        let term_bytes = |t: *mut CLeafTerm| sift_pg_base::guard::opt_slice((*t).term.cast::<u8>(), (*t).len as usize);
        let mut nuniq = 0usize;
        let mut uniq_heads = Vec::new();
        for group in opt_slice(all_ptr, n_all).chunk_by(|&a, &b| term_bytes(a) == term_bytes(b)) {
            for &tj in group {
                (*tj).w = w;
            }
            uniq_heads.push(group[0]);
            nuniq += 1;
        }
        opt_slice_mut(all_ptr, nuniq).copy_from_slice(&uniq_heads);
        l.nuniq = nuniq as i32;
    }
    Ok(())
}
pub(crate) fn bind_scoring_rs(p: &mut CSiftPlan) -> Result<(), SiftError> {
    unsafe {
        let (k1, b) = eval_index_k1_b(&*((*p.st).index));
        let avgdl = if p.stats.avgdl > 0.0 { p.stats.avgdl as f32 } else { 1.0f32 };
        sift_kern_bm25_init(&raw mut p.bm, k1, b, avgdl);
        crate::eval_api::bind_field_params(p, k1, b);
        for i in 0..(p.nleaves.max(0) as usize) {
            if opt_slice(p.leaves, p.nleaves.max(0) as usize)[i].scoring {
                weigh_leaf(p, i)?;
            }
        }
    }
    Ok(())
}
crate::pg_safe_fns! {
pub(crate) fn score_wbuf_rs(p: &mut CSiftPlan) {
        let leaves = opt_slice(p.leaves, p.nleaves.max(0) as usize);
        let hits = opt_slice_mut(p.mhit, p.nmhit.max(0) as usize);
        for h in hits {
            let tfs = WbufTfsView::from_ref(&*h.tfs);
            let knorm = p.bm.c0 + p.bm.c1 * f32::from(tfs.dl);
            let mut score = 0.0f32;
            for (&leaf_idx, &tf_raw) in tfs.leaf.iter().zip(tfs.tf.iter()) {
                let l = &leaves[leaf_idx as usize];
                let w = if l.nuniq > 0 { (*(*l.uniq)).w } else { 0.0f32 };
                let tf = f32::from(tf_raw);
                let k = if l.field != 0 && usize::from(l.field) <= tfs.field_dl.len() {
                    let f = usize::from(l.field - 1);
                    p.bmf[f].c0 + p.bmf[f].c1 * f32::from(tfs.field_dl[f])
                } else {
                    knorm
                };
                score += w * (tf / (tf + k));
            }
            h.score = score;
        }
    }
}
/* ---- Direct infallible C-ABI exports ---- */
pub unsafe extern "C" fn sift_shared_dir(shared: *const c_void) -> *const SiftDirSnapshot {
    unsafe { shared.byte_add(size_of::<CSharedBind>()).cast() }
}
crate::pg_safe_fns! {
pub fn leaf_weighed<'a>(leaf: &'a CEvalLeaf, term: &[c_char]) -> Option<&'a CLeafTerm> {
        let uniq = opt_slice(leaf.uniq, leaf.nuniq.max(0) as usize);
        let key = opt_slice(term.as_ptr().cast::<u8>(), term.len());
        let idx = uniq.binary_search_by(|&lt| leaf_term_bytes(&*lt).cmp(key)).unwrap_or(0);
        uniq.get(idx).map(|&lt| &*lt)
    }
pub(crate) fn export_bind<'a>(
    dir: &SiftDirSnapshot,
    plan: Option<&CSiftPlan>,
    context: &'a sift_abi::HostMemCtx,
) -> Result<&'a mut [core::mem::MaybeUninit<u8>], SiftError> {
        let dir_len = eval_dir_bytes(dir)?;
        let pv = plan.map(|p| Bm25PlanView::from_ref(p));
        let h = if let Some(plan) = plan {
            CSharedBind {
                dir_len,
                seg_ndocs: plan.seg_ndocs,
                seg_sum_dl: plan.seg_sum_dl,
                wbuf_ndocs: plan.wbuf_ndocs,
                wbuf_sum_dl: plan.wbuf_sum_dl,
                seg_fdocs: plan.seg_fdocs,
                seg_fsum: plan.seg_fsum,
                wbuf_fdocs: plan.wbuf_fdocs,
                wbuf_fsum: plan.wbuf_fsum,
                nmhit: plan.nmhit,
                nleaves: plan.nleaves,
            }
        } else {
            CSharedBind { dir_len, ..sift_pg_base::zero::FromZeros::new_zeroed() }
        };
        let mut total = size_of::<CSharedBind>() + dir_len;
        if let Some(pv) = &pv {
            total += pv.mhit.len() * size_of::<CSharedHit>();
            for leaf in pv.leaves {
                let n = leaf.wbuf_terms().map_or(0, std::collections::HashMap::len);
                total += size_of::<i32>() + n * size_of::<CWbufTermEnt>();
            }
        }
        let raw = crate::host::pg_alloc_res(Some(context), total, false, pv.is_some())?.as_mut_ptr().cast::<u8>();
        let bytes = opt_slice_mut(raw.cast::<core::mem::MaybeUninit<u8>>(), total);
        let mut at = bytes.as_mut_ptr().cast::<u8>();
        sift_pg_base::guard::copy_opt((&raw const h).cast(), at, size_of::<CSharedBind>());
        at = at.add(size_of::<CSharedBind>());
        sift_pg_base::guard::copy_opt(ptr::from_ref(dir).cast::<u8>(), at, dir_len);
        at = at.add(dir_len);
        let Some(pv) = pv else { return Ok(bytes) };
        for mh in pv.mhit {
            let sh = CSharedHit { key: mh.key, score: mh.score, needs_heap: mh.needs_heap };
            sift_pg_base::guard::copy_opt((&raw const sh).cast(), at, size_of::<CSharedHit>());
            at = at.add(size_of::<CSharedHit>());
        }
        for leaf in pv.leaves {
            let tab = leaf.wbuf_terms();
            let n = tab.map_or(0, std::collections::HashMap::len) as c_int;
            sift_pg_base::guard::copy_opt((&raw const n).cast(), at, size_of::<i32>());
            at = at.add(size_of::<i32>());
            for ent in tab.into_iter().flat_map(std::collections::HashMap::values) {
                sift_pg_base::guard::copy_opt(ptr::from_ref(ent).cast::<u8>(), at, size_of::<CWbufTermEnt>());
                at = at.add(size_of::<CWbufTermEnt>());
            }
        }
        Ok(bytes)
    }
}
