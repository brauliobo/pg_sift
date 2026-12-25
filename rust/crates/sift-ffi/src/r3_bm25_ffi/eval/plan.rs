//! Leaf resolution, phrase preparation, `SiftPlan` binding, blob prefetch, and C-ABI entrypoints.

use crate::r3_bm25_ffi::status::status_ok;
use crate::st_try;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;
use sift_abi::format::SIFT_SEG_IMMUTABLE;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::r3_bm25_ffi::eval_abi::{
    CEvalLeaf, CEvalNode, CLeafTerm, CSharedBind, CSiftIndexState, CSiftPlan, CSiftPlanStats,
    CSiftQuery, CSiftTidBridge, EN_AND, EN_LEAF, EN_NOTHING, EN_OR, SIFT_BIND_CAPPED,
    SIFT_BIND_NO_READS, SIFT_BIND_SCORE, SIFT_PREFIX_KEY_MAX, SQ_TERM, WIDE_TOP_MAX,
    r3_eval_bind_field_totals, r3_eval_dir_nsegs, r3_eval_dir_seg, r3_eval_limit_plan_expansions,
    r3_eval_limit_query_leaves, r3_eval_matcher_create, r3_eval_max_expansions,
    r3_eval_post_blob_range_uncached, r3_eval_prefix_cache_has, r3_eval_query_leaves_err,
    r3_eval_sr_prefetch_multi, r3_eval_state_open_dir, r3_eval_state_query,
    r3_eval_state_query_any, r3_eval_term_hash, r3_eval_wide_memo_check,
};
use crate::r3_bm25_ffi::host::{check_interrupts, r3_host_alloc};
use crate::r3_bm25_ffi::liveness::seg_live_totals_rs;
use crate::r3_bm25_ffi::seg_abi::{
    CSiftAttrTest, CSiftSegment, SIFT_SEG_DIRTY, SIFT_TERM_POS, r3_seg_sr_release,
};
use crate::r3_bm25_ffi::segment::sift_seg_close;
use crate::r3_bm25_ffi::tail::{
    tail_conj_sb_span_rs, tail_defer_leaf_rs, tail_wide_key_rs, tail_widen_leaf_rs,
};
use crate::r3_bm25_ffi::wbind::{bind_scoring_rs, bind_wbuf_rs, import_wbuf_rs, score_wbuf_rs};

use super::relax::{Place, complement_branch, en_make, expand_bounded_rs, relax, state_segment};

unsafe fn distinct_terms(p: &CSiftPlan, l: &CEvalLeaf) -> i64 {
    let mut n = 0i64;
    // SAFETY: `l.nterms` and `l.terms` have length `p.nsegs`.
    unsafe {
        for s in 0..(p.nsegs as usize) {
            n += i64::from(*l.nterms.add(s));
        }
        let max_exp = i64::from(r3_eval_max_expansions());
        if p.nsegs == 1 || n <= max_exp {
            return n;
        }
        let mut all: Vec<&[u8]> = Vec::with_capacity(n as usize);
        for s in 0..(p.nsegs as usize) {
            let nt = *l.nterms.add(s) as usize;
            let ts = *l.terms.add(s);
            for i in 0..nt {
                let t = &*ts.add(i);
                all.push(slice::from_raw_parts(t.term.cast::<u8>(), t.len as usize));
            }
        }
        all.sort_unstable();
        all.dedup();
        all.len() as i64
    }
}

unsafe fn conj_selective_sibling(p: &CSiftPlan, l_ptr: *const CEvalLeaf) -> bool {
    if p.root.is_null() || p.nsegs == 0 {
        return false;
    }
    // SAFETY: `p.root`, `p.leaves`, `p.seg` are valid.
    unsafe {
        let root = &*p.root;
        if root.kind != EN_AND {
            return false;
        }
        for c in 0..(root.nchild as usize) {
            let ch = &*(*root.child.add(c));
            if ch.kind != EN_LEAF {
                continue;
            }
            let sib = p.leaves.add(ch.leaf as usize);
            if ptr::eq(sib, l_ptr) || (*(*sib).node).kind != SQ_TERM {
                continue;
            }
            let mut df = 0u64;
            let mut multi_sb = false;
            for s in 0..(p.nsegs as usize) {
                if *(*sib).nterms.add(s) == 0 {
                    return true;
                }
                df += u64::from((*(*(*sib).terms.add(s))).info.df);
                let h = &*(*(*p.seg.add(s))).hdr;
                multi_sb |= h.sb_hi > h.sb_lo;
            }
            if multi_sb && df <= (p.seg_ndocs / 16).max(1) {
                return true;
            }
        }
        false
    }
}

unsafe fn resolve_leaf(
    p: &mut CSiftPlan,
    leaf_idx: usize,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `p.leaves[leaf_idx]` is valid.
    unsafe {
        let l_ptr = p.leaves.add(leaf_idx);
        let node = (*l_ptr).node;
        let rem = (p.exp_budget - p.exp_used).max(0);
        let max_exp = r3_eval_max_expansions();
        if (*node).kind == SQ_TERM {
            (*l_ptr).m = ptr::null_mut();
            (*l_ptr).hash = r3_eval_term_hash((*node).text.cast(), (*node).textlen);
        } else {
            status_ok(r3_eval_matcher_create(node, &raw mut (*l_ptr).m, err))?;
        }
        let conj_narrow = !(*l_ptr).m.is_null()
            && !p.capped
            && (*l_ptr).phrase.is_null()
            && conj_selective_sibling(p, l_ptr);
        let leaf_lim = if conj_narrow {
            max_exp.min(WIDE_TOP_MAX)
        } else {
            max_exp
        };
        let lim = if (*l_ptr).m.is_null() {
            max_exp
        } else {
            leaf_lim.min(rem)
        };
        let mut over = !(*l_ptr).m.is_null() && !p.capped && lim == 0 && p.nsegs > 0;
        let mut hit_plan = over;
        let ns = p.nsegs.max(0) as usize;
        let mut nt_p: *mut c_void = ptr::null_mut();
        status_ok(r3_host_alloc(
            p.mcxt,
            ns.max(1) * size_of::<c_int>(),
            true,
            false,
            &raw mut nt_p,
            err,
        ))?;
        (*l_ptr).nterms = nt_p.cast();
        let mut ts_p: *mut c_void = ptr::null_mut();
        status_ok(r3_host_alloc(
            p.mcxt,
            ns.max(1) * size_of::<*mut CLeafTerm>(),
            true,
            false,
            &raw mut ts_p,
            err,
        ))?;
        (*l_ptr).terms = ts_p.cast();
        (*l_ptr).tail_none = 1.0;

        if !(*l_ptr).m.is_null() && !p.capped && (*l_ptr).phrase.is_null() && !over && p.nsegs > 0 {
            let mut key = [0u8; SIFT_PREFIX_KEY_MAX];
            let keylen = tail_wide_key_rs(&*node, &mut key);
            if keylen > 0 {
                if p.scoring && !p.recheck && (*l_ptr).scoring {
                    if r3_eval_wide_memo_check(p, key.as_ptr().cast(), keylen, lim) {
                        tail_defer_leaf_rs(p, &mut *l_ptr, err)?;
                        return Ok(());
                    }
                } else {
                    let mut all_cached = true;
                    for s in 0..ns {
                        let (sb_lo, sb_hi) = tail_conj_sb_span_rs(p, &*l_ptr, s, err)?;
                        if sb_lo <= sb_hi
                            && !r3_eval_prefix_cache_has(
                                *p.seg.add(s),
                                key.as_ptr().cast(),
                                keylen,
                                p.scoring && (*l_ptr).scoring,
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
                        tail_widen_leaf_rs(p, &mut *l_ptr, err)?;
                        return Ok(());
                    }
                }
            }
        }

        for s in 0..ns {
            if over {
                break;
            }
            check_interrupts(err)?;
            let first_over = expand_bounded_rs(p, &mut *l_ptr, s, false, lim, 0, None, err)?;
            if first_over && !(*l_ptr).m.is_null() && !p.capped {
                let dirty = ((*(*p.seg.add(s))).entry.flags & SIFT_SEG_DIRTY) != 0;
                over = !dirty || expand_bounded_rs(p, &mut *l_ptr, s, true, lim, 0, None, err)?;
            }
        }
        if !(*l_ptr).m.is_null()
            && !p.capped
            && !over
            && distinct_terms(p, &*l_ptr) > i64::from(lim)
        {
            let mut any_dirty = false;
            for s in 0..ns {
                if ((*(*p.seg.add(s))).entry.flags & SIFT_SEG_DIRTY) != 0 {
                    expand_bounded_rs(p, &mut *l_ptr, s, true, lim, 0, None, err)?;
                    any_dirty = true;
                }
            }
            over = !any_dirty || distinct_terms(p, &*l_ptr) > i64::from(lim);
        }
        if over && lim < leaf_lim {
            hit_plan = true;
        }
        if !(*l_ptr).m.is_null() && !over {
            let mut added = 0i64;
            for s in 0..ns {
                added += i64::from(*(*l_ptr).nterms.add(s));
            }
            if !p.capped && added > i64::from(rem) {
                over = true;
                hit_plan = true;
            } else {
                p.exp_used += added.min(i64::from(rem)) as c_int;
            }
        }
        if over
            && p.scoring
            && !p.recheck
            && (*l_ptr).scoring
            && (*l_ptr).phrase.is_null()
            && !hit_plan
        {
            tail_defer_leaf_rs(p, &mut *l_ptr, err)?;
        } else if over {
            tail_widen_leaf_rs(p, &mut *l_ptr, err)?;
        }
    }
    Ok(())
}

unsafe fn phrase_prepare(p: &mut CSiftPlan, err: *mut SiftErrBuf) -> Result<(), SiftStatus> {
    if p.nphr == 0 {
        return Ok(());
    }
    // SAFETY: `p.phr`, `p.leaves`, `p.seg` are valid.
    unsafe {
        let nl = p.nleaves.max(1) as usize;
        let ns = p.nsegs.max(0) as usize;
        let mut df = vec![0u64; nl];
        let mut seen = vec![false; nl];
        p.pleaf =
            crate::r3_bm25_ffi::host::host_alloc_typed::<c_int>(p.mcxt, nl, false, false, err)?;
        for i in 0..(p.nphr as usize) {
            let ph = &*p.phr.add(i);
            for j in 0..(ph.nterms as usize) {
                let lf = *ph.leaf.add(j) as usize;
                if df[lf] == 0 {
                    let l = &*p.leaves.add(lf);
                    for s in 0..ns {
                        if *l.nterms.add(s) > 0 {
                            df[lf] += u64::from((*(*l.terms.add(s))).info.df);
                        }
                    }
                }
                if !seen[lf] && ph.required {
                    *p.pleaf.add(p.npleaf as usize) = lf as c_int;
                    p.npleaf += 1;
                }
                seen[lf] |= ph.required;
            }
        }
        let mut phok_p: *mut c_void = ptr::null_mut();
        status_ok(r3_host_alloc(
            p.mcxt,
            (ns * (p.nphr as usize)).max(1),
            false,
            true,
            &raw mut phok_p,
            err,
        ))?;
        p.phok = phok_p.cast();
        let mut sh_p: *mut c_void = ptr::null_mut();
        status_ok(r3_host_alloc(
            p.mcxt,
            ns.max(1),
            true,
            false,
            &raw mut sh_p,
            err,
        ))?;
        p.segheap = sh_p.cast();
        for i in 0..(p.nphr as usize) {
            let ph = &mut *p.phr.add(i);
            let nt = ph.nterms as usize;
            ph.order = crate::r3_bm25_ffi::host::host_alloc_typed::<c_int>(
                p.mcxt,
                nt.max(1),
                false,
                false,
                err,
            )?;
            let mut order: Vec<c_int> = (0..ph.nterms).collect();
            let ph_leaf = ph.leaf;
            order.sort_by_key(|&j| (df[*ph_leaf.add(j as usize) as usize], j));
            ptr::copy_nonoverlapping(order.as_ptr(), ph.order, nt);
            for s in 0..ns {
                let mut ok = true;
                for j in 0..nt {
                    let l = &*p.leaves.add(*ph_leaf.add(j) as usize);
                    ok &= *l.nterms.add(s) == 0
                        || ((*(*l.terms.add(s))).info.flags & SIFT_TERM_POS) != 0;
                }
                *p.phok.add(s * (p.nphr as usize) + i) = ok;
                *p.segheap.add(s) |= !ok;
            }
        }
        p.heap |= p.wbuf_heap;
        for s in 0..ns {
            p.heap |= *p.segheap.add(s);
        }
    }
    Ok(())
}

/* ---- Direct infallible C-ABI exports ---- */

/// # Safety
/// `st` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_state_close(st: *mut CSiftIndexState) {
    // SAFETY: `st` and `st.priv_segs` are valid.
    unsafe {
        let n = r3_eval_dir_nsegs((*st).dir) as usize;
        for i in 0..n {
            let seg = *(*st).priv_segs.add(i);
            if !seg.is_null() {
                sift_seg_close(seg);
            }
        }
    }
}

/// # Safety
/// `plan` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_stats(plan: *const CSiftPlan) -> *const CSiftPlanStats {
    // SAFETY: caller provides valid `plan`.
    unsafe { &raw const (*plan).stats }
}

/// # Safety
/// `plan` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_set_filter(
    plan: *mut CSiftPlan,
    filter: *const crate::r3_bm25_ffi::eval_abi::CSiftFilter,
) {
    // SAFETY: caller provides valid `plan`.
    unsafe { (*plan).filter = filter };
}

/// # Safety
/// `plan` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_set_tidbridge(
    plan: *mut CSiftPlan,
    bridge: *const CSiftTidBridge,
) {
    // SAFETY: caller provides valid `plan`.
    unsafe { (*plan).bridge = bridge };
}

/// # Safety
/// `plan` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_set_attrs(
    plan: *mut CSiftPlan,
    tests: *const CSiftAttrTest,
    n: c_int,
) {
    // SAFETY: caller provides valid `plan`.
    unsafe {
        (*plan).attrs = tests;
        (*plan).nattrs = n;
    }
}

/* ---- Fallible C-ABI entrypoints ---- */

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_state_open_dir(
    index: *mut c_void,
    mcxt: *mut c_void,
    dir: *const c_void,
    out: *mut *mut CSiftIndexState,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `r3_eval_state_open_dir`.
    unsafe { r3_eval_state_open_dir(index, mcxt, dir, out, err) }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_state_query(
    st: *mut CSiftIndexState,
    q: *const c_char,
    len: c_int,
    out: *mut *mut CSiftQuery,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `r3_eval_state_query`.
    unsafe { r3_eval_state_query(st, q, len, out, err) }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_state_query_any(
    st: *mut CSiftIndexState,
    texts: *const *mut c_void,
    n: c_int,
    out: *mut *mut CSiftQuery,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `r3_eval_state_query_any`.
    unsafe { r3_eval_state_query_any(st, texts, n, out, err) }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_expand_tail(
    p: *mut CSiftPlan,
    l: *mut CEvalLeaf,
    s: c_int,
    limit: c_int,
    min_bound: c_int,
    left_out: *mut u8,
    out_over: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        let dirty = ((*(*(*p).seg.add(s as usize))).entry.flags & SIFT_SEG_DIRTY) != 0;
        let mut lo = 0u8;
        match expand_bounded_rs(
            &mut *p,
            &mut *l,
            s as usize,
            dirty,
            limit,
            min_bound,
            Some(&mut lo),
            err,
        ) {
            Ok(over) => {
                if !left_out.is_null() {
                    *left_out = lo;
                }
                *out_over = over;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}

/// # Safety
/// Caller provides valid pointers.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_r3_plan_bind(
    st: *mut CSiftIndexState,
    queries: *mut *mut CSiftQuery,
    nqueries: c_int,
    flags: c_int,
    shared: *const c_void,
    bridge: *const CSiftTidBridge,
    out: *mut *mut CSiftPlan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid `st` and `queries[0..nqueries]`.
    unsafe {
        let max_leaves = r3_eval_limit_query_leaves();
        let mut total_q_leaves = 0;
        for i in 0..(nqueries as usize) {
            total_q_leaves += (*(*queries.add(i))).nleaves;
            if total_q_leaves > max_leaves {
                return r3_eval_query_leaves_err(max_leaves, err);
            }
        }
        let mcxt = (*st).mcxt;
        let raw_p = match crate::r3_bm25_ffi::host::host_alloc_typed::<CSiftPlan>(
            mcxt, 1, true, false, err,
        ) {
            Ok(p) => p,
            Err(status) => return status,
        };
        let p = &mut *raw_p;
        let roots = match crate::r3_bm25_ffi::host::host_alloc_typed::<*mut CEvalNode>(
            mcxt,
            nqueries.max(1) as usize,
            false,
            false,
            err,
        ) {
            Ok(r) => r,
            Err(status) => return status,
        };
        p.st = st;
        p.exp_budget = r3_eval_limit_plan_expansions();
        p.bridge = bridge;
        p.queries = queries;
        p.nqueries = nqueries;
        p.mcxt = mcxt;
        p.nfields = (*st).nfields;
        let dir_nsegs = r3_eval_dir_nsegs((*st).dir);
        let dsz = (dir_nsegs.max(1) as usize) * size_of::<c_int>();
        let mut sno_p: *mut c_void = ptr::null_mut();
        st_try!(r3_host_alloc(mcxt, dsz, false, false, &raw mut sno_p, err));
        p.segno = sno_p.cast();
        let mut wno_p: *mut c_void = ptr::null_mut();
        st_try!(r3_host_alloc(mcxt, dsz, false, false, &raw mut wno_p, err));
        p.wbufno = wno_p.cast();
        for i in 0..dir_nsegs {
            if (*r3_eval_dir_seg((*st).dir, i)).kind != SIFT_SEG_IMMUTABLE {
                *p.wbufno.add(p.nwbuf as usize) = i;
                p.nwbuf += 1;
            } else {
                *p.segno.add(p.nsegs as usize) = i;
                p.nsegs += 1;
            }
        }
        p.stats.nwbuf = p.nwbuf;
        p.capped = (flags & SIFT_BIND_CAPPED) != 0;
        p.no_reads = (flags & SIFT_BIND_NO_READS) != 0;
        p.scoring = (flags & SIFT_BIND_SCORE) != 0;
        let mut seg_p: *mut c_void = ptr::null_mut();
        let status = r3_host_alloc(
            mcxt,
            (p.nsegs.max(1) as usize) * size_of::<*mut CSiftSegment>(),
            false,
            false,
            &raw mut seg_p,
            err,
        );
        crate::try_status!(status);
        p.seg = seg_p.cast();
        for s in 0..(p.nsegs as usize) {
            let seg = match state_segment(&mut *st, *p.segno.add(s) as usize, err) {
                Ok(seg) => seg,
                Err(status) => return status,
            };
            *p.seg.add(s) = seg;
        }
        if !shared.is_null() {
            let h = &*shared.cast::<CSharedBind>();
            p.seg_ndocs = h.seg_ndocs;
            p.seg_sum_dl = h.seg_sum_dl;
        } else {
            for s in 0..(p.nsegs as usize) {
                let mut n = 0u64;
                let mut sum = 0u64;
                if let Err(status) =
                    seg_live_totals_rs(&mut *(*p.seg.add(s)), &raw mut n, &raw mut sum, err)
                {
                    return status;
                }
                p.seg_ndocs += n;
                p.seg_sum_dl += sum;
                r3_seg_sr_release(&raw mut (*(*p.seg.add(s))).sr);
            }
        }
        p.stats.ndocs = p.seg_ndocs as f64;
        p.stats.avgdl = p.seg_sum_dl as f64;

        for i in 0..(nqueries as usize) {
            let r = match relax(
                p,
                (*(*queries.add(i))).root,
                true,
                Place {
                    positive: true,
                    required: true,
                },
                false,
                err,
            ) {
                Ok(r) => r,
                Err(status) => return status,
            };
            *roots.add(i) = r;
            p.recheck |= p.rescore;
            if (*r).kind == EN_NOTHING {
                p.root = r;
                p.stats.ndocs = p.seg_ndocs as f64;
                p.stats.avgdl = if p.stats.ndocs > 0.0 {
                    (p.seg_sum_dl as f64) / p.stats.ndocs
                } else {
                    0.0
                };
                *out = raw_p.cast();
                return SiftStatus::Ok;
            }
        }
        p.root = match en_make(p, EN_AND, nqueries, roots, err) {
            Ok(r) => r,
            Err(status) => return status,
        };
        p.complement = match complement_branch(p.root, err) {
            Ok(b) => b,
            Err(status) => return status,
        };
        if p.recheck && !p.scoring {
            let saved_rescore = p.rescore;
            let sroots = match crate::r3_bm25_ffi::host::host_alloc_typed::<*mut CEvalNode>(
                mcxt,
                nqueries.max(1) as usize,
                false,
                false,
                err,
            ) {
                Ok(r) => r,
                Err(status) => return status,
            };
            let mut any = true;
            for i in 0..(nqueries as usize) {
                let r = match relax(
                    p,
                    (*(*queries.add(i))).root,
                    false,
                    Place {
                        positive: true,
                        required: true,
                    },
                    true,
                    err,
                ) {
                    Ok(r) => r,
                    Err(status) => return status,
                };
                *sroots.add(i) = r;
                any &= (*r).kind != EN_NOTHING;
            }
            p.rescore = saved_rescore;
            if any {
                p.sure = match en_make(p, EN_AND, nqueries, sroots, err) {
                    Ok(r) => r,
                    Err(status) => return status,
                };
            }
        }
        for i in 0..(p.nleaves as usize) {
            if (*(*p.leaves.add(i)).node).kind == SQ_TERM
                && let Err(status) = resolve_leaf(p, i, err)
            {
                return status;
            }
        }
        for i in 0..(p.nleaves as usize) {
            if (*(*p.leaves.add(i)).node).kind != SQ_TERM
                && let Err(status) = resolve_leaf(p, i, err)
            {
                return status;
            }
        }
        let status = r3_eval_bind_field_totals(p, shared, err);
        crate::try_status!(status);
        if !shared.is_null() {
            if let Err(status) = import_wbuf_rs(p, &*shared.cast::<CSharedBind>(), err) {
                return status;
            }
        } else if let Err(status) = bind_wbuf_rs(p, err) {
            return status;
        }
        if let Err(status) = phrase_prepare(p, err) {
            return status;
        }
        if p.scoring && p.complement {
            let mut pos_raw: *mut c_void = ptr::null_mut();
            let status = r3_host_alloc(
                mcxt,
                (p.nleaves.max(1) as usize) * size_of::<*mut CEvalNode>(),
                false,
                false,
                &raw mut pos_raw,
                err,
            );
            crate::try_status!(status);
            let pos = pos_raw.cast::<*mut CEvalNode>();
            let mut n = 0usize;
            for i in 0..(p.nleaves as usize) {
                let l = &*p.leaves.add(i);
                if l.scoring && (*l.node).boost > 0.0 {
                    let node = match en_make(p, EN_LEAF, 0, ptr::null_mut(), err) {
                        Ok(nd) => nd,
                        Err(status) => return status,
                    };
                    (*node).leaf = i as c_int;
                    *pos.add(n) = node;
                    n += 1;
                }
            }
            if n > 0 {
                p.score_root = match en_make(p, EN_OR, n as c_int, pos, err) {
                    Ok(r) => r,
                    Err(status) => return status,
                };
            }
        }
        if p.scoring {
            if let Err(status) = bind_scoring_rs(p, err) {
                return status;
            }
            if shared.is_null() {
                score_wbuf_rs(p);
            }
        }
        *out = raw_p.cast();
    }
    SiftStatus::Ok
}

/// # Safety
/// `plan` must be valid.
pub unsafe extern "C" fn sift_rs_r3_plan_prefetch_blobs(
    plan: *const CSiftPlan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `plan` and its segment/leaf arrays are valid.
    unsafe {
        let p = &*plan;
        let mut srs: Vec<*mut c_void> = Vec::new();
        let mut offs: Vec<u64> = Vec::new();
        let mut lens: Vec<u64> = Vec::new();
        for i in 0..(p.nleaves as usize) {
            let l = &*p.leaves.add(i);
            for s in 0..(p.nsegs as usize) {
                let seg = *p.seg.add(s);
                let nt = *l.nterms.add(s) as usize;
                let ts = *l.terms.add(s);
                for j in 0..nt {
                    let t = &*ts.add(j);
                    let mut off = 0u64;
                    let mut len = 0u64;
                    if t.blob.is_null()
                        && r3_eval_post_blob_range_uncached(
                            seg,
                            &raw const t.info,
                            &raw mut off,
                            &raw mut len,
                        )
                    {
                        srs.push((&raw mut (*seg).sr).cast());
                        offs.push(off);
                        lens.push(len);
                    }
                }
            }
        }
        if srs.len() > 1 {
            return r3_eval_sr_prefetch_multi(
                srs.as_ptr(),
                offs.as_ptr(),
                lens.as_ptr(),
                srs.len(),
                err,
            );
        }
    }
    SiftStatus::Ok
}
