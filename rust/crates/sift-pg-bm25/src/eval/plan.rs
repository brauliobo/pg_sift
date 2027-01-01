use super::relax::{Place, complement_branch, en_make, expand_bounded_rs, relax};
use crate::eval_abi::{
    CEvalLeaf, CEvalNode, CLeafTerm, CSharedBind, CSiftIndexState, CSiftPlan, CSiftPlanStats, CSiftQuery,
    CSiftTidBridge, EN_AND, EN_LEAF, EN_NOTHING, EN_OR, SIFT_BIND_CAPPED, SIFT_BIND_NO_READS, SIFT_BIND_SCORE,
    SIFT_PREFIX_KEY_MAX, SQ_TERM, WIDE_MAX_MAX, eval_limit_plan_expansions, eval_limit_query_leaves,
    eval_max_expansions, eval_query_leaves_err, eval_sr_prefetch_multi,
};
use crate::host::{alloc_typed, check_interrupts_err, pg_alloc_res};
use crate::liveness::seg_live_totals_rs;
use crate::seg_abi::{CSiftAttrTest, SIFT_SEG_DIRTY, SIFT_TERM_POS, seg_sr_release};
use crate::segment::sift_seg_close;
use crate::tail::{tail_conj_sb_span_rs, tail_defer_leaf_rs, tail_wide_key_rs, tail_widen_leaf_rs};
use crate::views::{Bm25PlanView, EvalLeafView, EvalNodeView, leaf_term_bytes};
use crate::wbind::{bind_scoring_rs, bind_wbuf_rs, import_wbuf_rs, score_wbuf_rs};
use core::ffi::c_int;
use core::ptr;

use sift_bm25::varint::term_hash;
use sift_host::SiftError;
use sift_pg_base::guard::{copy_opt, opt_slice, opt_slice_mut};
fn distinct_terms(p: &CSiftPlan, l: &CEvalLeaf) -> i64 {
    // SAFETY: `l.nterms` and `l.terms` are valid for `p.segments.len()` segments.
    unsafe {
        let nsegs = p.segments.len();
        let lv = EvalLeafView::from_ref(l, nsegs);
        let n = lv.total_seg_terms() as i64;
        let max_exp = i64::from(eval_max_expansions());
        if p.segments.len() == 1 || n <= max_exp {
            return n;
        }
        let mut all: Vec<&[u8]> = Vec::with_capacity(n as usize);
        for s in 0..nsegs {
            for t in lv.seg_terms(s) {
                all.push(leaf_term_bytes(t));
            }
        }
        all.sort_unstable();
        all.dedup();
        all.len() as i64
    }
}
fn conj_selective_sibling(p: &CSiftPlan, l_ptr: &CEvalLeaf) -> bool {
    if p.root.is_null() || p.segments.len() == 0 {
        return false;
    }
    // SAFETY: caller guarantees `p`, its root, leaves, and segments are valid.
    unsafe {
        let pv = Bm25PlanView::from_ref(p);
        let Some(root) = pv.root else {
            return false;
        };
        let rv = EvalNodeView::from_ref(root);
        if rv.kind() != EN_AND {
            return false;
        }
        for &ch_ptr in rv.children {
            let ch = &*ch_ptr;
            if ch.kind != EN_LEAF {
                continue;
            }
            let Some(sib_v) = pv.leaf_view(ch.leaf as usize) else {
                continue;
            };
            if ptr::eq(sib_v.raw, l_ptr) || sib_v.node.is_none_or(|n| n.kind != SQ_TERM as i32) {
                continue;
            }
            let (mut df, mut multi_sb) = (0u64, false);
            for (s, seg_ptr) in p.segments.iter().enumerate() {
                let terms = sib_v.seg_terms(s);
                if terms.is_empty() {
                    return true;
                }
                df += u64::from(terms[0].info.df);
                let h = seg_ptr.header();
                multi_sb |= h.sb_hi > h.sb_lo;
            }
            if multi_sb && df <= (p.seg_ndocs / 16).max(1) {
                return true;
            }
        }
        false
    }
}
fn resolve_leaf(p: &mut CSiftPlan, leaf_idx: usize) -> Result<(), SiftError> {
    unsafe {
        let l_ptr: *mut CEvalLeaf = &raw mut opt_slice_mut(p.leaves, p.nleaves.max(0) as usize)[leaf_idx];
        let node = (&*l_ptr).node;
        let node_ref = &*node;
        let rem = (p.exp_budget - p.exp_used).max(0);
        let max_exp = eval_max_expansions();
        let (has_m, leaf_scoring, leaf_phrase_null) = {
            let l = &mut *l_ptr;
            if node_ref.kind == SQ_TERM as i32 {
                l.m = ptr::null_mut();
                l.hash = term_hash(opt_slice(node_ref.text.cast(), node_ref.textlen.max(0) as usize));
            } else {
                l.m = crate::host::own_box(
                    crate::host::pg_mcxt_current().as_ref(),
                    crate::matcher::TermMatcher::new(&*node.cast())?,
                )?;
            }
            (!l.m.is_null(), l.scoring, l.phrase.is_null())
        };
        let conj_narrow = has_m && !p.capped && leaf_phrase_null && conj_selective_sibling(p, &*l_ptr);
        let leaf_lim = if conj_narrow { max_exp.min(WIDE_MAX_MAX) } else { max_exp };
        let lim = if !has_m { max_exp } else { leaf_lim.min(rem) };
        let mut over = has_m && !p.capped && lim == 0 && p.segments.len() > 0;
        let mut hit_plan = over;
        let ns = p.segments.len();
        {
            let l = &mut *l_ptr;
            l.nterms = alloc_typed::<c_int>(p.mcxt.as_ref(), ns.max(1), true, false)?.as_mut_ptr().cast::<c_int>();
            l.terms = alloc_typed::<*mut CLeafTerm>(p.mcxt.as_ref(), ns.max(1), true, false)?
                .as_mut_ptr()
                .cast::<*mut CLeafTerm>();
            l.tail_none = 1.0;
        }
        if has_m && !p.capped && leaf_phrase_null && !over && p.segments.len() > 0 {
            let mut key = [0u8; SIFT_PREFIX_KEY_MAX];
            let keylen = tail_wide_key_rs(node_ref, &mut key);
            if keylen > 0 {
                if p.scoring && !p.recheck && leaf_scoring {
                    if crate::wmemo_prefix_api::sift_wide_memo_check(p, &key[..keylen as usize], lim) {
                        tail_defer_leaf_rs(p, &mut *l_ptr)?;
                        return Ok(());
                    }
                } else {
                    let mut all_cached = true;
                    for s in 0..ns {
                        let (sb_lo, sb_hi) = tail_conj_sb_span_rs(p, &*l_ptr, s)?;
                        let seg = p.segments.get_mut(s);
                        if sb_lo <= sb_hi
                            && !crate::wmemo_prefix_api::sift_prefix_cache_has(
                                seg,
                                &key[..keylen as usize],
                                p.scoring && leaf_scoring,
                                0,
                                sb_lo,
                                sb_hi,
                                lim,
                            )
                        {
                            all_cached = false;
                            break;
                        }
                    }
                    if all_cached {
                        tail_widen_leaf_rs(p, &mut *l_ptr)?;
                        return Ok(());
                    }
                }
            }
        }
        for s in 0..ns {
            if over {
                break;
            }
            check_interrupts_err()?;
            let first_over = expand_bounded_rs(p, &mut *l_ptr, s, false, lim, 0, None)?;
            if first_over && has_m && !p.capped {
                let seg = p.segments.get(s);
                let dirty = (seg.entry.flags & SIFT_SEG_DIRTY) != 0;
                over = !dirty || expand_bounded_rs(p, &mut *l_ptr, s, true, lim, 0, None)?;
            }
        }
        if has_m && !p.capped && !over && distinct_terms(p, &*l_ptr) > i64::from(lim) {
            let mut any_dirty = false;
            for s in 0..ns {
                let seg = p.segments.get(s);
                if (seg.entry.flags & SIFT_SEG_DIRTY) != 0 {
                    expand_bounded_rs(p, &mut *l_ptr, s, true, lim, 0, None)?;
                    any_dirty = true;
                }
            }
            over = !any_dirty || distinct_terms(p, &*l_ptr) > i64::from(lim);
        }
        if over && lim < leaf_lim {
            hit_plan = true;
        }
        if has_m && !over {
            let added: i64 = opt_slice((&*l_ptr).nterms, ns).iter().map(|&nt| i64::from(nt)).sum();
            if !p.capped && added > i64::from(rem) {
                over = true;
                hit_plan = true;
            } else {
                p.exp_used += added.min(i64::from(rem)) as c_int;
            }
        }
        if over && p.scoring && !p.recheck && leaf_scoring && leaf_phrase_null && !hit_plan {
            tail_defer_leaf_rs(p, &mut *l_ptr)?;
        } else if over {
            tail_widen_leaf_rs(p, &mut *l_ptr)?;
        }
    }
    Ok(())
}
fn phrase_prepare(p: &mut CSiftPlan) -> Result<(), SiftError> {
    if p.nphr == 0 {
        return Ok(());
    }
    unsafe {
        let nl = p.nleaves.max(1) as usize;
        let ns = p.segments.len();
        let nphr = p.nphr as usize;
        let mut df = vec![0u64; nl];
        let mut seen = vec![false; nl];
        p.pleaf = alloc_typed::<c_int>(p.mcxt.as_ref(), nl, false, false)?.as_mut_ptr().cast::<c_int>();
        let pleaf_sl = opt_slice_mut(p.pleaf, nl);
        let leaves = opt_slice(p.leaves, nl);
        for ph in opt_slice(p.phr, nphr) {
            for &lf_i in opt_slice(ph.leaf, ph.nterms.max(0) as usize) {
                let lf = lf_i as usize;
                if df[lf] == 0 {
                    let l = &leaves[lf];
                    let nterms = opt_slice(l.nterms, ns);
                    let terms = opt_slice(l.terms, ns);
                    for (&nt, &t_ptr) in nterms.iter().zip(terms.iter()) {
                        if nt > 0 {
                            df[lf] += u64::from((&*t_ptr).info.df);
                        }
                    }
                }
                if !seen[lf] && ph.required {
                    pleaf_sl[p.npleaf as usize] = lf as c_int;
                    p.npleaf += 1;
                }
                seen[lf] |= ph.required;
            }
        }
        p.phok = pg_alloc_res(p.mcxt.as_ref(), (ns * nphr).max(1), false, true)?.as_mut_ptr().cast();
        p.segheap = pg_alloc_res(p.mcxt.as_ref(), ns.max(1), true, false)?.as_mut_ptr().cast();
        let phok_sl = opt_slice_mut(p.phok, (ns * nphr).max(1));
        let segheap_sl = opt_slice_mut(p.segheap, ns.max(1));
        for (i, ph) in opt_slice_mut(p.phr, nphr).iter_mut().enumerate() {
            let nt = ph.nterms as usize;
            ph.order = alloc_typed::<c_int>(p.mcxt.as_ref(), nt.max(1), false, false)?.as_mut_ptr().cast::<c_int>();
            let mut order: Vec<c_int> = (0..ph.nterms).collect();
            let ph_leaves = opt_slice(ph.leaf, nt);
            sift_host::sort::sort_by_key(&mut order[..], |&j| (df[ph_leaves[j as usize] as usize], j));
            sift_pg_base::guard::copy_opt(order.as_ptr(), ph.order, nt);
            for (s, segheap_s) in segheap_sl.iter_mut().enumerate().take(ns) {
                let mut ok = true;
                for &lf_i in ph_leaves {
                    let l = &leaves[lf_i as usize];
                    let l_nt = opt_slice(l.nterms, ns)[s];
                    ok &= l_nt == 0 || ((&*opt_slice(l.terms, ns)[s]).info.flags & SIFT_TERM_POS) != 0;
                }
                phok_sl[s * nphr + i] = ok;
                *segheap_s |= !ok;
            }
        }
        p.heap |= p.wbuf_heap;
        for &sh in &segheap_sl[..ns] {
            p.heap |= sh;
        }
    }
    Ok(())
}
/* ---- Direct infallible C-ABI exports ---- */
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_state_close(st: *mut CSiftIndexState) {
    unsafe {
        let st = &*st;
        let n = crate::dispatch::live::pg_dir_segs(&*st.dir).len();
        for &seg in opt_slice(st.priv_segs, n) {
            if let Some(seg) = seg.as_mut() {
                sift_seg_close(seg);
            }
        }
    }
}
pub fn sift_plan_stats(plan: &CSiftPlan) -> &CSiftPlanStats {
    &plan.stats
}
pub fn sift_plan_set_filter(plan: &mut CSiftPlan, filter: Option<&crate::eval_abi::CSiftFilter>) {
    plan.filter = filter.map_or(core::ptr::null(), core::ptr::from_ref);
}
pub fn sift_plan_set_tidbridge(plan: &mut CSiftPlan, bridge: Option<&CSiftTidBridge>) {
    plan.bridge = bridge.map_or(core::ptr::null(), core::ptr::from_ref);
}
pub unsafe fn sift_plan_set_attrs(plan: &mut CSiftPlan, tests: &[CSiftAttrTest]) {
    plan.attrs = tests.as_ptr();
    plan.nattrs = tests.len() as c_int;
}
pub(crate) unsafe fn bind_plan<'a>(
    st: &'a mut CSiftIndexState,
    queries_sl: &[&CSiftQuery],
    flags: c_int,
    shared: Option<&CSharedBind>,
    bridge: Option<&CSiftTidBridge>,
) -> Result<&'a mut CSiftPlan, SiftError> {
    unsafe {
        let max_leaves = eval_limit_query_leaves();
        let nq = queries_sl.len();
        let nqueries = nq as i32;
        let mut total_q_leaves = 0;
        for &q_ptr in queries_sl {
            total_q_leaves += q_ptr.nleaves;
            if total_q_leaves > max_leaves {
                eval_query_leaves_err(max_leaves)?;
            }
        }

        let mcxt = st.mcxt.as_ref();
        let p = &mut *alloc_typed::<CSiftPlan>(mcxt, 1, true, false)?.as_mut_ptr().cast::<CSiftPlan>();
        let roots = alloc_typed::<*mut CEvalNode>(mcxt, nqueries.max(1) as usize, false, false)?
            .as_mut_ptr()
            .cast::<*mut CEvalNode>();
        let roots_sl = opt_slice_mut(roots, nq);
        p.st = st;
        p.exp_budget = eval_limit_plan_expansions();
        p.bridge = bridge.map_or(ptr::null(), ptr::from_ref);
        p.queries =
            alloc_typed::<*mut CSiftQuery>(mcxt, nq.max(1), false, false)?.as_mut_ptr().cast::<*mut CSiftQuery>();
        copy_opt(queries_sl.as_ptr().cast(), p.queries, nq);
        p.nqueries = nqueries;
        p.mcxt = st.mcxt;
        p.nfields = st.nfields;
        (p.segments, p.wbufno) = crate::eval_abi::PlanSegments::bind(&mut *st)?;
        p.stats.nwbuf = p.wbufno.len() as i32;
        p.capped = (flags & SIFT_BIND_CAPPED) != 0;
        p.no_reads = (flags & SIFT_BIND_NO_READS) != 0;
        p.scoring = (flags & SIFT_BIND_SCORE) != 0;
        if let Some(h) = shared {
            p.seg_ndocs = h.seg_ndocs;
            p.seg_sum_dl = h.seg_sum_dl;
        } else {
            for seg in p.segments.iter_mut() {
                let (n, sum) = seg_live_totals_rs(seg)?;
                p.seg_ndocs += n;
                p.seg_sum_dl += sum;
                seg_sr_release(&mut seg.sr);
            }
        }
        p.stats.ndocs = p.seg_ndocs as f64;
        p.stats.avgdl = p.seg_sum_dl as f64;
        for (slot, &q_ptr) in roots_sl.iter_mut().zip(queries_sl.iter()) {
            let r = relax(mcxt, p, &*q_ptr.root, true, Place { positive: true, required: true }, false)?;
            *slot = ptr::from_ref(r).cast_mut();
            p.recheck |= p.rescore;
            if r.kind == EN_NOTHING {
                p.root = ptr::from_ref(r).cast_mut();
                p.stats.ndocs = p.seg_ndocs as f64;
                p.stats.avgdl = if p.stats.ndocs > 0.0 { (p.seg_sum_dl as f64) / p.stats.ndocs } else { 0.0 };
                return Ok(p);
            }
        }
        p.root = ptr::from_ref(en_make(mcxt, EN_AND, opt_slice(roots.cast(), nq), -1, -1)?).cast_mut();
        p.complement = complement_branch(&*p.root)?;
        if p.recheck && !p.scoring {
            let saved_rescore = p.rescore;
            let sroots = alloc_typed::<*mut CEvalNode>(mcxt, nqueries.max(1) as usize, false, false)?
                .as_mut_ptr()
                .cast::<*mut CEvalNode>();
            let sroots_sl = opt_slice_mut(sroots, nq);
            let mut any = true;
            for (slot, &q_ptr) in sroots_sl.iter_mut().zip(queries_sl.iter()) {
                let r = relax(mcxt, p, &*q_ptr.root, false, Place { positive: true, required: true }, true)?;
                *slot = ptr::from_ref(r).cast_mut();
                any &= r.kind != EN_NOTHING;
            }
            p.rescore = saved_rescore;
            if any {
                p.sure = ptr::from_ref(en_make(mcxt, EN_AND, opt_slice(sroots.cast(), nq), -1, -1)?).cast_mut();
            }
        }
        let nleaves_u = p.nleaves.max(0) as usize;
        for i in 0..nleaves_u {
            let node_kind = (&*opt_slice(p.leaves, nleaves_u)[i].node).kind;
            if node_kind == SQ_TERM as i32 {
                resolve_leaf(p, i)?;
            }
        }
        for i in 0..nleaves_u {
            let node_kind = (&*opt_slice(p.leaves, nleaves_u)[i].node).kind;
            if node_kind != SQ_TERM as i32 {
                resolve_leaf(p, i)?;
            }
        }
        crate::eval_api::bind_field_totals_rs(&mut *p, shared)?;
        if let Some(shared) = shared {
            import_wbuf_rs(p, shared)?;
        } else {
            bind_wbuf_rs(p)?;
        }
        phrase_prepare(p)?;
        if p.scoring && p.complement {
            let pos = alloc_typed::<*mut CEvalNode>(mcxt, p.nleaves.max(1) as usize, false, false)?
                .as_mut_ptr()
                .cast::<*mut CEvalNode>();
            let pos_sl = opt_slice_mut(pos, nleaves_u);
            let mut n = 0usize;
            for i in 0..nleaves_u {
                let l = &opt_slice(p.leaves, nleaves_u)[i];
                if l.scoring && (&*l.node).boost > 0.0 {
                    let node = en_make(mcxt, EN_LEAF, &[], i as c_int, -1)?;
                    pos_sl[n] = ptr::from_ref(node).cast_mut();
                    n += 1;
                }
            }
            if n > 0 {
                p.score_root = ptr::from_ref(en_make(mcxt, EN_OR, opt_slice(pos.cast(), n), -1, -1)?).cast_mut();
            }
        }
        if p.scoring {
            bind_scoring_rs(p)?;
            if shared.is_none() {
                score_wbuf_rs(p);
            }
        }
        Ok(p)
    }
}
pub(crate) unsafe fn prefetch_blobs(p: &CSiftPlan) -> Result<(), SiftError> {
    unsafe {
        let mut ranges = Vec::new();
        let nsegs = p.segments.len();
        for l in opt_slice(p.leaves, p.nleaves.max(0) as usize) {
            let leaf = EvalLeafView::from_ref(l, nsegs);
            for (s, seg) in p.segments.iter().enumerate() {
                let sr = &seg.sr;
                for t in leaf.seg_terms(s) {
                    if !t.resident()
                        && let Some((off, len)) = crate::posting_api::uncached_blob_range(sr, &t.info)
                    {
                        ranges.push(crate::dispatch::eval::EvalMultiRange { sr, off, len });
                    }
                }
            }
        }
        if ranges.len() > 1 {
            eval_sr_prefetch_multi(&ranges)?;
        }
        Ok(())
    }
}
