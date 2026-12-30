use crate::eval_abi::{
    CEvalLeaf, CLeafTerm, CSharedBind, CSharedHit, CSiftIndexState, CSiftPlan, CTopTerms,
    CWbufTermEnt, eval_dir_bytes, eval_dir_read, eval_index_k1_b, eval_mtab_count, eval_mtab_dump,
};
use crate::host::{pg_alloc, pg_pfree};
use crate::kernels::{sift_kern_bm25_init, sift_kern_idf, sift_kern_term_weight};
use crate::status::status_ok;
use crate::tail::{
    tail_top_install_rs, tail_wbuf_terms_rs, tail_weigh_top_rs, tail_wide_blended_df_rs,
};
use crate::views::{Bm25PlanView, EvalLeafView, WbufTfsView, leaf_term_bytes};
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::handles::SiftDirSnapshot;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
fn leaf_blended_df(ndocs: f64, ldf: &[f64]) -> f64 {
    if ldf.len() == 1 {
        return ldf[0];
    }
    if ndocs <= 0.0 || ldf.is_empty() {
        return 0.0;
    }
    let (mut max_df, mut none) = (0.0f64, 0.0f64);
    for &d in ldf {
        if d >= ndocs {
            return ndocs;
        }
        if d > max_df {
            max_df = d;
        }
        none += (1.0 - d / ndocs).ln();
    }
    let df = ndocs * (1.0 - none.exp());
    df.max(max_df).min(ndocs)
}
fn weigh_leaf(p: &mut CSiftPlan, leaf_idx: usize, err: &mut SiftErrBuf) -> Result<(), SiftStatus> {
    unsafe {
        let l_ptr = p.leaves.add(leaf_idx);
        let l = &mut *l_ptr;
        let mut tt = CTopTerms {
            e: 0,
            n: 0,
            t: ptr::null_mut(),
        };
        let mut all_ptr: *mut *mut CLeafTerm = ptr::null_mut();
        let mut n_all = 0usize;
        let df_blend = if !l.wide.is_null() {
            if !l.deferred {
                tail_wide_blended_df_rs(p, l, None, None, err)?
            } else {
                let mut warm_df = 0.0f64;
                if crate::wmemo_prefix_api::sift_wide_memo_warm(p, l, &raw mut warm_df) {
                    warm_df
                } else {
                    let mut nterms = 0u64;
                    let df = tail_weigh_top_rs(p, l, &mut tt, Some(&mut nterms), err)?;
                    crate::wmemo_prefix_api::sift_wide_memo_store(p, l, df, l.all_mb, nterms);
                    df
                }
            }
        } else {
            let nsegs = p.nsegs.max(0) as usize;
            let lv = EvalLeafView::from_ref(l, nsegs);
            let seg_n = lv.total_seg_terms();
            let wb_n = eval_mtab_count(l.mtab.cast()).max(0) as usize;
            let total = (seg_n + wb_n).max(1);
            let mut raw_a = ptr::null_mut();
            status_ok(pg_alloc(
                p.mcxt,
                total * size_of::<*mut CLeafTerm>(),
                false,
                true,
                &raw mut raw_a,
                err,
            ))?;
            all_ptr = raw_a.cast();
            let mut idx = 0usize;
            for (&nt_raw, &ts) in lv.nterms.iter().zip(lv.terms.iter()) {
                let nt = nt_raw.max(0) as usize;
                for j in 0..nt {
                    *all_ptr.add(idx) = ts.add(j);
                    idx += 1;
                }
            }
            idx += tail_wbuf_terms_rs(l, all_ptr.add(idx), err)? as usize;
            n_all = idx;
            let all_slice = opt_slice_mut(all_ptr, n_all);
            sift_host::sort::sort_by(&mut all_slice[..], &mut |&a, &b| {
                leaf_term_bytes(&*a).cmp(leaf_term_bytes(&*b))
            });
            let ldf: Vec<f64> = all_slice
                .chunk_by(|&a, &b| leaf_term_bytes(&*a) == leaf_term_bytes(&*b))
                .filter_map(|grp| {
                    let df: f64 = grp.iter().map(|&t| f64::from((*t).info.ldf)).sum();
                    (df > 0.0).then_some(df)
                })
                .collect();
            leaf_blended_df(p.stats.ndocs, &ldf)
        };
        let w = sift_kern_term_weight(
            (*l.node).boost,
            sift_kern_idf(p.stats.ndocs, df_blend),
            p.bm.k1,
        );
        if !l.wide.is_null() {
            let t = crate::host::host_alloc_typed::<CLeafTerm>(p.mcxt, 1, true, false, err)?;
            (*t).term = l.wide;
            (*t).len = l.widelen;
            (*t).w = w;
            l.wide_w = w;
            if l.deferred {
                if !l.warm {
                    tail_top_install_rs(p, l, &mut tt, w, err)?;
                }
            } else {
                for s in 0..(p.nsegs as usize) {
                    if *l.nterms.add(s) > 0 {
                        (*(*l.terms.add(s))).w = w;
                    }
                }
            }
            l.uniq = crate::host::host_alloc_typed::<*mut CLeafTerm>(p.mcxt, 1, false, false, err)?;
            *l.uniq = t;
            l.nuniq = 1;
            return Ok(());
        }
        l.uniq = all_ptr;
        let mut i = 0usize;
        while i < n_all {
            let ti = *all_ptr.add(i);
            let si = sift_pg_base::guard::opt_slice((*ti).term.cast::<u8>(), (*ti).len as usize);
            let mut j = i;
            while j < n_all {
                let tj = *all_ptr.add(j);
                let sj =
                    sift_pg_base::guard::opt_slice((*tj).term.cast::<u8>(), (*tj).len as usize);
                if sj != si {
                    break;
                }
                (*tj).w = w;
                j += 1;
            }
            *all_ptr.add(l.nuniq as usize) = ti;
            l.nuniq += 1;
            i = j;
        }
    }
    Ok(())
}
pub(crate) fn bind_scoring_rs(p: &mut CSiftPlan, err: &mut SiftErrBuf) -> Result<(), SiftStatus> {
    unsafe {
        let (mut k1, mut b) = (0.0f32, 0.0f32);
        eval_index_k1_b((*p.st).index, &raw mut k1, &raw mut b);
        let avgdl = if p.stats.avgdl > 0.0 {
            p.stats.avgdl as f32
        } else {
            1.0f32
        };
        sift_kern_bm25_init(&raw mut p.bm, k1, b, avgdl);
        crate::eval_api::bind_field_params(p, k1, b);
        for i in 0..(p.nleaves as usize) {
            if (*p.leaves.add(i)).scoring {
                weigh_leaf(p, i, err)?;
            }
        }
    }
    Ok(())
}
pub(crate) fn score_wbuf_rs(p: &mut CSiftPlan) {
    // SAFETY: `p.leaves` and `p.mhit` are valid for `p.nleaves` and `p.nmhit` entries.
    unsafe {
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
pub unsafe fn leaf_weighed(leaf: &CEvalLeaf, term: &[c_char]) -> *const CLeafTerm {
    // SAFETY: caller guarantees `leaf.uniq` entries and their term pointers are valid.
    unsafe {
        let uniq = opt_slice(leaf.uniq, leaf.nuniq.max(0) as usize);
        let key = opt_slice(term.as_ptr().cast::<u8>(), term.len());
        let idx = uniq
            .binary_search_by(|&lt| leaf_term_bytes(&*lt).cmp(key))
            .unwrap_or(0);
        uniq.get(idx).copied().unwrap_or(ptr::null_mut())
    }
}
/* ---- Fallible C-ABI entrypoints ---- */
pub unsafe fn sift_rs_r3_plan_export(
    p: *const CSiftPlan,
    len_out: *mut usize,
    out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller guarantees `p`, `len_out`, and plan arrays are valid.
    unsafe {
        let plan = &*p;
        let pv = Bm25PlanView::from_ref(plan);
        let dir = (*plan.st).dir;
        let dir_len = eval_dir_bytes(dir);
        let h = CSharedBind {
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
        };
        let mut total =
            size_of::<CSharedBind>() + dir_len + pv.mhit.len() * size_of::<CSharedHit>();
        for leaf in pv.leaves {
            let n = eval_mtab_count(leaf.mtab.cast()).max(0) as usize;
            total += size_of::<i32>() + n * size_of::<CWbufTermEnt>();
        }
        let mut raw = ptr::null_mut();
        crate::try_status!(pg_alloc(
            ptr::null_mut(),
            total,
            false,
            true,
            &raw mut raw,
            err
        ));
        let mut at = raw.cast::<u8>();
        sift_pg_base::guard::copy_opt((&raw const h).cast(), at, size_of::<CSharedBind>());
        at = at.add(size_of::<CSharedBind>());
        sift_pg_base::guard::copy_opt(dir.cast::<u8>(), at, dir_len);
        at = at.add(dir_len);
        for mh in pv.mhit {
            let sh = CSharedHit {
                key: mh.key,
                score: mh.score,
                needs_heap: mh.needs_heap,
            };
            sift_pg_base::guard::copy_opt((&raw const sh).cast(), at, size_of::<CSharedHit>());
            at = at.add(size_of::<CSharedHit>());
        }
        for leaf in pv.leaves {
            let mtab = leaf.mtab;
            let n = eval_mtab_count(mtab.cast()).max(0);
            sift_pg_base::guard::copy_opt((&raw const n).cast(), at, size_of::<i32>());
            at = at.add(size_of::<i32>());
            if n > 0 {
                let mut tmp =
                    vec![<CWbufTermEnt as sift_pg_base::zero::FromZeros>::new_zeroed(); n as usize];
                let got = eval_mtab_dump(mtab.cast(), tmp.as_mut_ptr(), n) as usize;
                sift_pg_base::guard::copy_opt(
                    tmp.as_ptr().cast::<u8>(),
                    at,
                    got * size_of::<CWbufTermEnt>(),
                );
                at = at.add(got * size_of::<CWbufTermEnt>());
            }
        }
        *len_out = total;
        *out = raw;
    }
    SiftStatus::Ok
}
pub unsafe fn sift_rs_r3_dir_export(
    dir: *const c_void,
    len_out: *mut usize,
    out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let dir_len = eval_dir_bytes(dir);
        let mut h: CSharedBind = sift_pg_base::zero::FromZeros::new_zeroed();
        h.dir_len = dir_len;
        let total = size_of::<CSharedBind>() + dir_len;
        let mut raw = ptr::null_mut();
        crate::try_status!(pg_alloc(
            ptr::null_mut(),
            total,
            false,
            false,
            &raw mut raw,
            err
        ));
        let dst = raw.cast::<u8>();
        sift_pg_base::guard::copy_opt((&raw const h).cast(), dst, size_of::<CSharedBind>());
        sift_pg_base::guard::copy_opt(dir.cast::<u8>(), dst.add(size_of::<CSharedBind>()), dir_len);
        *len_out = total;
        *out = raw;
    }
    SiftStatus::Ok
}
pub unsafe fn sift_rs_r3_index_dir_export(
    index: *mut HostRel,
    len_out: *mut usize,
    out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let dir = match eval_dir_read(index) {
            Ok(d) => d,
            Err(e) => return sift_pg_base::guard::write_error(err, &e),
        };
        let st = sift_rs_r3_dir_export(dir, len_out, out, err);
        pg_pfree(dir);
        st
    }
}
pub unsafe fn sift_rs_r3_state_open_shared(
    index: *mut HostRel,
    mcxt: *mut sift_abi::HostMemCtx,
    shared: *const c_void,
    out: &mut *mut CSiftIndexState,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let dir = if shared.is_null() {
            ptr::null()
        } else {
            sift_shared_dir(shared)
        };
        match crate::dispatch::eval::eval_state_open_dir_raw(index, mcxt, dir.cast()) {
            Ok(s) => {
                *out = s;
                SiftStatus::Ok
            }
            Err(e) => sift_pg_base::guard::write_error(err, &e),
        }
    }
}
