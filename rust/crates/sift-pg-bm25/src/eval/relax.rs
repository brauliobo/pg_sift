use crate::SiftTermInfo;
use crate::eval_abi::{
    CEvalLeaf, CEvalNode, CLeafTerm, CPhraseCheck, CSiftIndexState, CSiftPlan, CSiftQNode, EN_ALL,
    EN_AND, EN_LEAF, EN_NOT, EN_NOTHING, EN_OR, SIFT_PREFIX_SEP, SQ_ALL, SQ_AND, SQ_NOT,
    SQ_NOTHING, SQ_OR, SQ_PHRASE, SQ_PREFIX, SQ_TERM, eval_dict_scan_matcher, eval_dir_seg,
    eval_matcher_match, eval_term_encode_field,
};
use crate::host::{
    alloc_typed, check_interrupts_err, check_stack_err, host_grow_typed, pg_alloc_res, repalloc_res,
};
use crate::liveness::{seg_lookup_rs, seg_term_live_rs, seg_term_stats_rs};
use crate::seg_abi::{
    CSiftSegment, SIFT_FIELD_BASE, SIFT_MAX_TERM_BYTES, SIFT_TERM_INLINE, seg_sr_release,
};
use crate::segment::sift_rs_r3_seg_open;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
#[repr(transparent)]
struct SyncEvalNode(CEvalNode);
unsafe impl Sync for SyncEvalNode {}
static NOTHING_NODE: SyncEvalNode = SyncEvalNode(CEvalNode {
    kind: EN_NOTHING,
    leaf: 0,
    nchild: 0,
    child: ptr::null_mut(),
    phrase: -1,
});
static ALL_NODE: SyncEvalNode = SyncEvalNode(CEvalNode {
    kind: EN_ALL,
    leaf: 0,
    nchild: 0,
    child: ptr::null_mut(),
    phrase: -1,
});
#[derive(Copy, Clone)]
pub(super) struct Place {
    pub(super) positive: bool,
    pub(super) required: bool,
}
pub(super) fn state_segment(
    st: &mut CSiftIndexState,
    i: usize,
) -> Result<*mut CSiftSegment, SiftError> {
    unsafe {
        let slot = &mut opt_slice_mut(st.priv_segs, i + 1)[i];
        if slot.is_null() {
            let entry = eval_dir_seg(st.dir, i as i32);
            let mut seg = ptr::null_mut();
            host_result!(sift_rs_r3_seg_open(
                st.index,
                entry,
                st.mcxt,
                false,
                &raw mut seg
            ))?;
            seg_sr_release(&raw mut (&mut *seg).sr);
            *slot = seg;
        }
        Ok(*slot)
    }
}
pub(super) unsafe fn en_make(
    p: &mut CSiftPlan,
    kind: c_int,
    nchild: c_int,
    child: *mut *mut CEvalNode,
) -> Result<*mut CEvalNode, SiftError> {
    unsafe {
        if nchild == 1 && kind != EN_NOT {
            return Ok(*child);
        }
        let raw = alloc_typed::<CEvalNode>(p.mcxt, 1, false, false)?;
        *raw = CEvalNode {
            kind,
            leaf: -1,
            nchild,
            child,
            phrase: -1,
        };
        Ok(raw)
    }
}
unsafe fn en_leaf(
    p: &mut CSiftPlan,
    node: *const CSiftQNode,
    at: Place,
    phrase: *const CSiftQNode,
    field: u8,
) -> Result<*mut CEvalNode, SiftError> {
    unsafe {
        let n = en_make(p, EN_LEAF, 0, ptr::null_mut())?;
        if p.nleaves == p.maxleaves {
            host_grow_typed(p.mcxt, &mut p.leaves, &mut p.maxleaves, 8, false)?;
        }
        let idx = p.nleaves as usize;
        let slot = &mut opt_slice_mut(p.leaves, p.maxleaves as usize)[idx];
        sift_pg_base::zero::zero_slice(slot, 1);
        slot.node = node;
        slot.field = field;
        slot.scoring = at.positive;
        slot.phrase = phrase;
        slot.optional = -1;
        if field != 0 && at.positive {
            p.fmask |= 1u32 << (field - 1);
        }
        p.rescore |= !phrase.is_null() && at.positive && !at.required;
        (&mut *n).leaf = p.nleaves;
        p.nleaves += 1;
        Ok(n)
    }
}
unsafe fn term_leaf(
    p: &mut CSiftPlan,
    n: &CSiftQNode,
    text: *mut c_char,
    len: c_int,
    at: Place,
    phrase: *const CSiftQNode,
) -> Result<*mut CEvalNode, SiftError> {
    unsafe {
        let t = &mut *alloc_typed::<CSiftQNode>(p.mcxt, 1, true, false)?;
        t.kind = SQ_TERM as i32;
        t.boost = n.boost;
        t.text = text;
        t.textlen = len;
        en_leaf(p, t, at, phrase, n.field)
    }
}
fn indexed_leaf(p: &mut CSiftPlan, n: &CSiftQNode, at: Place) -> Result<*mut CEvalNode, SiftError> {
    let cap = ((n.textlen as usize) + 2).max(SIFT_MAX_TERM_BYTES + 1);
    unsafe {
        let term = pg_alloc_res::<u8>(p.mcxt, cap, false, false)?;
        if n.kind == SQ_TERM as i32 {
            let len = eval_term_encode_field(term, n.field, n.text.cast(), n.textlen);
            return term_leaf(p, n, term.cast(), len, at, ptr::null());
        }
        let term_sl = opt_slice_mut(term, cap);
        let mut len = 0usize;
        if n.field != 0 {
            term_sl[len] = SIFT_FIELD_BASE + n.field - 1;
            len += 1;
        }
        term_sl[len] = SIFT_PREFIX_SEP;
        len += 1;
        sift_pg_base::guard::copy_opt(
            n.text.cast::<u8>(),
            term_sl[len..].as_mut_ptr(),
            n.textlen.max(0) as usize,
        );
        let e = term_leaf(p, n, term.cast(), (len as i32) + n.textlen, at, ptr::null())?;
        let leaf_idx = (&*e).leaf as usize;
        opt_slice_mut(p.leaves, p.nleaves as usize)[leaf_idx].gram = true;
        Ok(e)
    }
}
fn relax_phrase(
    p: &mut CSiftPlan,
    n: &CSiftQNode,
    at: Place,
    over: bool,
    positions: bool,
) -> Result<*mut CEvalNode, SiftError> {
    let nt = n.nterms.max(0) as usize;
    unsafe {
        let kids = alloc_typed::<*mut CEvalNode>(p.mcxt, nt.max(1), false, false)?;
        let leaf = alloc_typed::<c_int>(p.mcxt, nt.max(1), false, false)?;
        let kids_sl = opt_slice_mut(kids, nt.max(1));
        let leaf_sl = opt_slice_mut(leaf, nt.max(1));
        let termlens = opt_slice(n.termlens, nt);
        let mut seen: std::collections::HashMap<&[u8], usize> =
            std::collections::HashMap::with_capacity(nt);
        let mut nk = 0usize;
        for (i, &tptr) in opt_slice(n.terms, nt).iter().enumerate() {
            let tlen = termlens[i];
            let bytes = opt_slice(tptr.cast::<u8>(), tlen.max(0) as usize);
            if let Some(&prev_idx) = seen.get(bytes) {
                leaf_sl[i] = leaf_sl[prev_idx];
                continue;
            }
            seen.insert(bytes, i);
            let k = if n.field != 0 {
                let fbuf = pg_alloc_res::<u8>(p.mcxt, (tlen as usize) + 1, false, false)?;
                let flen = eval_term_encode_field(fbuf, n.field, tptr.cast(), tlen);
                term_leaf(p, n, fbuf.cast(), flen, at, n)?
            } else {
                term_leaf(p, n, tptr, tlen, at, n)?
            };
            kids_sl[nk] = k;
            leaf_sl[i] = (&*k).leaf;
            nk += 1;
        }
        let and = en_make(p, EN_AND, nk as i32, kids)?;
        if !positions {
            return Ok(and);
        }
        if p.nphr == p.phrcap {
            host_grow_typed(p.mcxt, &mut p.phr, &mut p.phrcap, 4, false)?;
        }
        let ph_idx = p.nphr;
        opt_slice_mut(p.phr, p.phrcap as usize)[ph_idx as usize] = CPhraseCheck {
            nterms: n.nterms,
            leaf,
            order: ptr::null_mut(),
            offs: n.offs,
            required: at.required,
            exclude: !over,
            node: and,
        };
        if !at.required {
            (&mut *and).phrase = ph_idx;
            if at.positive {
                let leaves = opt_slice_mut(p.leaves, p.nleaves as usize);
                for &lf_i in &leaf_sl[..nt] {
                    leaves[lf_i as usize].optional = ph_idx;
                }
            }
        }
        p.nphr += 1;
        Ok(and)
    }
}
pub(super) unsafe fn relax(
    p: &mut CSiftPlan,
    n_ptr: *const CSiftQNode,
    over: bool,
    at: Place,
    sure: bool,
) -> Result<*mut CEvalNode, SiftError> {
    unsafe {
        check_stack_err()?;
        let n = &*n_ptr;
        match n.kind as u32 {
            SQ_NOTHING => Ok((&raw const NOTHING_NODE.0).cast_mut()),
            SQ_ALL => Ok((&raw const ALL_NODE.0).cast_mut()),
            SQ_NOT => {
                let e = relax(
                    p,
                    *n.child,
                    !over,
                    Place {
                        positive: false,
                        required: false,
                    },
                    sure,
                )?;
                let e_kind = (&*e).kind;
                if e_kind == EN_NOTHING {
                    Ok((&raw const ALL_NODE.0).cast_mut())
                } else if e_kind == EN_ALL {
                    Ok((&raw const NOTHING_NODE.0).cast_mut())
                } else {
                    let kid = alloc_typed::<*mut CEvalNode>(p.mcxt, 1, false, false)?;
                    *kid = e;
                    en_make(p, EN_NOT, 1, kid)
                }
            }
            SQ_PHRASE => {
                if sure {
                    if over {
                        relax_phrase(p, n, at, over, false)
                    } else {
                        Ok((&raw const NOTHING_NODE.0).cast_mut())
                    }
                } else {
                    p.recheck |= !(at.required && at.positive);
                    relax_phrase(p, n, at, over, true)
                }
            }
            SQ_AND | SQ_OR => {
                let is_and = n.kind == SQ_AND as i32;
                let nch = n.nchild.max(0) as usize;
                let kids = alloc_typed::<*mut CEvalNode>(p.mcxt, nch.max(1), false, false)?;
                let kids_sl = opt_slice_mut(kids, nch.max(1));
                let (mut nk, mut any_all) = (0usize, false);
                for &ch in opt_slice(n.child, nch) {
                    let e = relax(
                        p,
                        ch,
                        over,
                        Place {
                            positive: at.positive,
                            required: at.required && is_and,
                        },
                        sure,
                    )?;
                    let e_kind = (&*e).kind;
                    if e_kind == EN_NOTHING && is_and {
                        return Ok((&raw const NOTHING_NODE.0).cast_mut());
                    }
                    any_all |= e_kind == EN_ALL;
                    if e_kind != EN_NOTHING && !(e_kind == EN_ALL && is_and) {
                        kids_sl[nk] = e;
                        nk += 1;
                    }
                }
                if nk == 0 {
                    return Ok(if is_and && any_all {
                        (&raw const ALL_NODE.0).cast_mut()
                    } else {
                        (&raw const NOTHING_NODE.0).cast_mut()
                    });
                }
                en_make(p, if is_and { EN_AND } else { EN_OR }, nk as i32, kids)
            }
            SQ_TERM | SQ_PREFIX => {
                let is_idx = if n.kind == SQ_TERM as i32 {
                    n.field != 0
                } else {
                    n.gram
                };
                if is_idx {
                    indexed_leaf(p, n, at)
                } else {
                    en_leaf(p, n, at, ptr::null(), n.field)
                }
            }
            _ => en_leaf(p, n, at, ptr::null(), n.field),
        }
    }
}
pub(super) unsafe fn complement_branch(n: *const CEvalNode) -> Result<bool, SiftError> {
    unsafe {
        check_stack_err()?;
        let node = &*n;
        match node.kind {
            EN_ALL => Ok(true),
            EN_NOT => Ok(!complement_branch(*node.child)?),
            EN_AND | EN_OR => {
                let is_or = node.kind == EN_OR;
                for &ch in opt_slice(node.child, node.nchild.max(0) as usize) {
                    if complement_branch(ch)? == is_or {
                        return Ok(is_or);
                    }
                }
                Ok(!is_or)
            }
            _ => Ok(false),
        }
    }
}
struct ExpandCtx {
    plan: *mut CSiftPlan,
    matcher: *mut c_void,
    kind: c_int,
    seg: *mut CSiftSegment,
    live_in: *mut CSiftSegment,
    terms: *mut CLeafTerm,
    n: c_int,
    cap: c_int,
    over: bool,
    limit: c_int,
    min_bound: c_int,
    left_out: u8,
    tail_none: f64,
    tail_postings: f64,
    tail_terms: f64,
    err: Option<SiftError>,
}
unsafe fn expand_add(
    e: &mut ExpandCtx,
    term: *const u8,
    len: c_int,
    info: &SiftTermInfo,
) -> Result<(), SiftError> {
    unsafe {
        let mcxt = (*e.plan).mcxt;
        if e.n == e.cap {
            let ncap = (e.cap * 2).max(4);
            let bytes = (ncap as usize) * size_of::<CLeafTerm>();
            e.terms = if e.terms.is_null() {
                pg_alloc_res(mcxt, bytes, false, false)?
            } else {
                repalloc_res(e.terms, bytes, false)?
            };
            e.cap = ncap;
        }
        let idx = e.n as usize;
        e.n += 1;
        let slot = &mut opt_slice_mut(e.terms, e.cap as usize)[idx];
        sift_pg_base::zero::zero_slice(slot, 1);
        slot.len = len;
        slot.info = *info;
        let tbuf = pg_alloc_res::<u8>(mcxt, (len.max(0) as usize).max(1), false, false)?;
        if len > 0 {
            sift_pg_base::guard::copy_opt(term, tbuf, len.max(0) as usize);
        }
        slot.term = tbuf.cast();
        if (info.flags & SIFT_TERM_INLINE) != 0 && info.pos_len > 0 {
            let pbuf = pg_alloc_res::<u8>(mcxt, info.pos_len as usize, false, false)?;
            sift_pg_base::guard::copy_opt(info.inline_pos, pbuf, info.pos_len as usize);
            slot.info.inline_pos = pbuf;
        }
    }
    Ok(())
}
unsafe extern "C" fn expand_visit_cb(
    arg: *mut c_void,
    term: *const u8,
    len: c_int,
    info: *const SiftTermInfo,
) -> bool {
    unsafe {
        let e = &mut *arg.cast::<ExpandCtx>();
        if e.err.is_some() {
            return false;
        }
        if (e.n & 1023) == 0
            && let Err(err) = check_interrupts_err()
        {
            e.err = Some(err);
            return false;
        }
        if len > 0 && *term == 0 {
            return true;
        }
        if !eval_matcher_match(e.matcher, term, len) {
            return true;
        }
        if !e.live_in.is_null() {
            match seg_term_live_rs(&mut *e.live_in, info) {
                Ok(true) => {}
                Ok(false) => return true,
                Err(err) => {
                    e.err = Some(err);
                    return false;
                }
            }
        }
        let mut live_info = *info;
        if let Err(err) = seg_term_stats_rs(&mut *e.seg, &mut live_info) {
            e.err = Some(err);
            return false;
        }
        if c_int::from(live_info.max_bound) < e.min_bound {
            e.left_out = e.left_out.max(live_info.max_bound);
            return true;
        }
        if e.n == e.limit {
            e.over = true;
            if !(*e.plan).capped || e.kind != SQ_PREFIX as i32 {
                return false;
            }
            let ndocs = (*e.plan).stats.ndocs.max(1.0);
            e.tail_none *= 1.0 - (f64::from(live_info.ldf) / ndocs).min(1.0);
            e.tail_postings += f64::from(live_info.ldf);
            e.tail_terms += 1.0;
            return true;
        }
        if let Err(err) = expand_add(e, term, len, &live_info) {
            e.err = Some(err);
            return false;
        }
        true
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn expand_bounded_rs(
    p: &mut CSiftPlan,
    l: &mut CEvalLeaf,
    s: usize,
    live_only: bool,
    limit: c_int,
    min_bound: c_int,
    left_out: Option<&mut u8>,
) -> Result<bool, SiftError> {
    unsafe {
        let seg = *p.seg.add(s);
        let mut e = ExpandCtx {
            plan: p,
            matcher: l.m,
            kind: (*l.node).kind,
            seg,
            live_in: if live_only { seg } else { ptr::null_mut() },
            terms: ptr::null_mut(),
            n: 0,
            cap: 0,
            over: false,
            limit,
            min_bound,
            left_out: 0,
            tail_none: 1.0,
            tail_postings: 0.0,
            tail_terms: 0.0,
            err: None,
        };
        if l.m.is_null() {
            let mut info = <SiftTermInfo as FromZeros>::new_zeroed();
            if seg_lookup_rs(
                &mut *seg,
                (*l.node).text.cast(),
                (*l.node).textlen,
                &raw mut info,
            )? {
                expand_add(&mut e, (*l.node).text.cast(), (*l.node).textlen, &info)?;
            }
        } else {
            eval_dict_scan_matcher((*seg).dict, l.m, expand_visit_cb, (&raw mut e).cast());
            if let Some(err) = e.err.take() {
                seg_sr_release(&raw mut (*seg).sr);
                return Err(err);
            }
        }
        seg_sr_release(&raw mut (*seg).sr);
        *l.nterms.add(s) = e.n;
        *l.terms.add(s) = e.terms;
        l.tail_none *= e.tail_none;
        l.tail_postings += e.tail_postings;
        l.tail_terms += e.tail_terms;
        if let Some(lo) = left_out {
            *lo = e.left_out;
        }
        Ok(e.over)
    }
}
