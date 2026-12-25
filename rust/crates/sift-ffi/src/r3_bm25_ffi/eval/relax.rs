//! SiftQL tree relaxation into `EvalNode` trees and bounded dictionary term expansion.

use crate::r3_bm25_ffi::status::status_ok;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::flip1_bm25::SiftTermInfo;

use crate::r3_bm25_ffi::eval_abi::{
    CEvalLeaf, CEvalNode, CLeafTerm, CPhraseCheck, CSiftIndexState, CSiftPlan, CSiftQNode, EN_ALL,
    EN_AND, EN_LEAF, EN_NOT, EN_NOTHING, EN_OR, SIFT_PREFIX_SEP, SQ_ALL, SQ_AND, SQ_NOT,
    SQ_NOTHING, SQ_OR, SQ_PHRASE, SQ_PREFIX, SQ_TERM, r3_eval_dict_scan_matcher, r3_eval_dir_seg,
    r3_eval_matcher_match, r3_eval_term_encode_field,
};
use crate::r3_bm25_ffi::host::{
    check_interrupts, r3_host_alloc, r3_host_check_stack, r3_host_repalloc,
};
use crate::r3_bm25_ffi::liveness::{
    seg_term_stats_rs, sift_rs_r3_seg_lookup, sift_rs_r3_seg_term_live,
};
use crate::r3_bm25_ffi::seg_abi::{
    CSiftSegment, SIFT_FIELD_BASE, SIFT_MAX_TERM_BYTES, SIFT_TERM_INLINE, r3_seg_sr_release,
};
use crate::r3_bm25_ffi::segment::sift_rs_r3_seg_open;

#[repr(transparent)]
struct SyncEvalNode(CEvalNode);

// SAFETY: immutable static sentinel nodes with null `child` pointer.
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

pub(super) unsafe fn state_segment(
    st: &mut CSiftIndexState,
    i: usize,
    err: *mut SiftErrBuf,
) -> Result<*mut CSiftSegment, SiftStatus> {
    // SAFETY: `st.priv_segs` holds `dir->nsegs` pointers.
    unsafe {
        let slot = st.priv_segs.add(i);
        if (*slot).is_null() {
            let entry = r3_eval_dir_seg(st.dir, i as c_int);
            let mut seg: *mut CSiftSegment = ptr::null_mut();
            status_ok(sift_rs_r3_seg_open(
                st.index,
                entry,
                st.mcxt,
                false,
                &raw mut seg,
                err,
            ))?;
            r3_seg_sr_release(&raw mut (*seg).sr);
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
    err: *mut SiftErrBuf,
) -> Result<*mut CEvalNode, SiftStatus> {
    if nchild == 1 && kind != EN_NOT {
        // SAFETY: `child` holds at least 1 pointer.
        return Ok(unsafe { *child });
    }
    let mut raw: *mut c_void = ptr::null_mut();
    // SAFETY: allocates in `p.mcxt`.
    unsafe {
        status_ok(r3_host_alloc(
            p.mcxt,
            size_of::<CEvalNode>(),
            false,
            false,
            &raw mut raw,
            err,
        ))?;
        *raw.cast::<CEvalNode>() = CEvalNode {
            kind,
            leaf: -1,
            nchild,
            child,
            phrase: -1,
        };
    }
    Ok(raw.cast())
}

unsafe fn en_leaf(
    p: &mut CSiftPlan,
    node: *const CSiftQNode,
    at: Place,
    phrase: *const CSiftQNode,
    field: u8,
    err: *mut SiftErrBuf,
) -> Result<*mut CEvalNode, SiftStatus> {
    // SAFETY: allocates in `p.mcxt` and grows `p.leaves`.
    unsafe {
        let n = en_make(p, EN_LEAF, 0, ptr::null_mut(), err)?;
        if p.nleaves == p.maxleaves {
            crate::r3_bm25_ffi::host::host_grow_typed(
                p.mcxt,
                &mut p.leaves,
                &mut p.maxleaves,
                8,
                false,
                err,
            )?;
        }
        let slot = p.leaves.add(p.nleaves as usize);
        ptr::write_bytes(slot, 0, 1);
        (*slot).node = node;
        (*slot).field = field;
        (*slot).scoring = at.positive;
        (*slot).phrase = phrase;
        (*slot).optional = -1;
        if field != 0 && at.positive {
            p.fmask |= 1u32 << (field - 1);
        }
        p.rescore |= !phrase.is_null() && at.positive && !at.required;
        (*n).leaf = p.nleaves;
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
    err: *mut SiftErrBuf,
) -> Result<*mut CEvalNode, SiftStatus> {
    // SAFETY: allocates `CSiftQNode` in `p.mcxt`.
    unsafe {
        let t = &mut *crate::r3_bm25_ffi::host::host_alloc_typed::<CSiftQNode>(
            p.mcxt, 1, true, false, err,
        )?;
        t.kind = SQ_TERM;
        t.boost = n.boost;
        t.text = text;
        t.textlen = len;
        en_leaf(p, t, at, phrase, n.field, err)
    }
}

unsafe fn indexed_leaf(
    p: &mut CSiftPlan,
    n: &CSiftQNode,
    at: Place,
    err: *mut SiftErrBuf,
) -> Result<*mut CEvalNode, SiftStatus> {
    let cap = ((n.textlen as usize) + 2).max(SIFT_MAX_TERM_BYTES + 1);
    let mut raw: *mut c_void = ptr::null_mut();
    // SAFETY: allocates in `p.mcxt`.
    unsafe {
        status_ok(r3_host_alloc(p.mcxt, cap, false, false, &raw mut raw, err))?;
        let term = raw.cast::<u8>();
        if n.kind == SQ_TERM {
            let len = r3_eval_term_encode_field(term, n.field, n.text.cast(), n.textlen);
            return term_leaf(p, n, term.cast(), len, at, ptr::null(), err);
        }
        let mut len = 0usize;
        if n.field != 0 {
            *term.add(len) = SIFT_FIELD_BASE + n.field - 1;
            len += 1;
        }
        *term.add(len) = SIFT_PREFIX_SEP;
        len += 1;
        ptr::copy_nonoverlapping(n.text.cast::<u8>(), term.add(len), n.textlen as usize);
        let e = term_leaf(
            p,
            n,
            term.cast(),
            (len as c_int) + n.textlen,
            at,
            ptr::null(),
            err,
        )?;
        (*p.leaves.add((*e).leaf as usize)).gram = true;
        Ok(e)
    }
}

unsafe fn relax_phrase(
    p: &mut CSiftPlan,
    n: &CSiftQNode,
    at: Place,
    over: bool,
    positions: bool,
    err: *mut SiftErrBuf,
) -> Result<*mut CEvalNode, SiftStatus> {
    let nt = n.nterms.max(0) as usize;
    // SAFETY: allocates in `p.mcxt` and reads `n.terms[0..nt]`.
    unsafe {
        let kids = crate::r3_bm25_ffi::host::host_alloc_typed::<*mut CEvalNode>(
            p.mcxt,
            nt.max(1),
            false,
            false,
            err,
        )?;
        let leaf = crate::r3_bm25_ffi::host::host_alloc_typed::<c_int>(
            p.mcxt,
            nt.max(1),
            false,
            false,
            err,
        )?;
        let mut seen: std::collections::HashMap<&[u8], usize> =
            std::collections::HashMap::with_capacity(nt);
        let mut nk = 0usize;
        for i in 0..nt {
            let tptr = *n.terms.add(i);
            let tlen = *n.termlens.add(i);
            let bytes = slice::from_raw_parts(tptr.cast::<u8>(), tlen.max(0) as usize);
            if let Some(&prev_idx) = seen.get(bytes) {
                *leaf.add(i) = *leaf.add(prev_idx);
                continue;
            }
            seen.insert(bytes, i);
            let k = if n.field != 0 {
                let mut fbuf: *mut c_void = ptr::null_mut();
                status_ok(r3_host_alloc(
                    p.mcxt,
                    (tlen as usize) + 1,
                    false,
                    false,
                    &raw mut fbuf,
                    err,
                ))?;
                let flen = r3_eval_term_encode_field(fbuf.cast(), n.field, tptr.cast(), tlen);
                term_leaf(p, n, fbuf.cast(), flen, at, n, err)?
            } else {
                term_leaf(p, n, tptr, tlen, at, n, err)?
            };
            *kids.add(nk) = k;
            *leaf.add(i) = (*k).leaf;
            nk += 1;
        }
        let and = en_make(p, EN_AND, nk as c_int, kids, err)?;
        if !positions {
            return Ok(and);
        }
        if p.nphr == p.phrcap {
            crate::r3_bm25_ffi::host::host_grow_typed(
                p.mcxt,
                &mut p.phr,
                &mut p.phrcap,
                4,
                false,
                err,
            )?;
        }
        let ph_idx = p.nphr;
        *p.phr.add(ph_idx as usize) = CPhraseCheck {
            nterms: n.nterms,
            leaf,
            order: ptr::null_mut(),
            offs: n.offs,
            required: at.required,
            exclude: !over,
            node: and,
        };
        if !at.required {
            (*and).phrase = ph_idx;
            if at.positive {
                for i in 0..nt {
                    (*p.leaves.add(*leaf.add(i) as usize)).optional = ph_idx;
                }
            }
        }
        p.nphr += 1;
        Ok(and)
    }
}

pub(crate) unsafe fn eval_matcher_check(
    matcher: *mut c_void,
    term: *const u8,
    len: c_int,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut matched = false;
    // SAFETY: delegates to `r3_eval_matcher_match`.
    let st = unsafe { r3_eval_matcher_match(matcher, term, len, &raw mut matched, err) };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(matched)
    }
}

pub(super) unsafe fn relax(
    p: &mut CSiftPlan,
    n_ptr: *const CSiftQNode,
    over: bool,
    at: Place,
    sure: bool,
    err: *mut SiftErrBuf,
) -> Result<*mut CEvalNode, SiftStatus> {
    // SAFETY: `n_ptr` is valid.
    unsafe {
        status_ok(r3_host_check_stack(err))?;
        let n = &*n_ptr;
        match n.kind {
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
                    err,
                )?;
                if (*e).kind == EN_NOTHING {
                    Ok((&raw const ALL_NODE.0).cast_mut())
                } else if (*e).kind == EN_ALL {
                    Ok((&raw const NOTHING_NODE.0).cast_mut())
                } else {
                    let kid = crate::r3_bm25_ffi::host::host_alloc_typed::<*mut CEvalNode>(
                        p.mcxt, 1, false, false, err,
                    )?;
                    *kid = e;
                    en_make(p, EN_NOT, 1, kid, err)
                }
            }
            SQ_PHRASE => {
                if sure {
                    if over {
                        relax_phrase(p, n, at, over, false, err)
                    } else {
                        Ok((&raw const NOTHING_NODE.0).cast_mut())
                    }
                } else {
                    p.recheck |= !(at.required && at.positive);
                    relax_phrase(p, n, at, over, true, err)
                }
            }
            SQ_AND | SQ_OR => {
                let is_and = n.kind == SQ_AND;
                let nch = n.nchild.max(0) as usize;
                let kids = crate::r3_bm25_ffi::host::host_alloc_typed::<*mut CEvalNode>(
                    p.mcxt,
                    nch.max(1),
                    false,
                    false,
                    err,
                )?;
                let mut nk = 0usize;
                let mut any_all = false;
                for i in 0..nch {
                    let e = relax(
                        p,
                        *n.child.add(i),
                        over,
                        Place {
                            positive: at.positive,
                            required: at.required && is_and,
                        },
                        sure,
                        err,
                    )?;
                    if (*e).kind == EN_NOTHING && is_and {
                        return Ok((&raw const NOTHING_NODE.0).cast_mut());
                    }
                    any_all |= (*e).kind == EN_ALL;
                    if (*e).kind != EN_NOTHING && !((*e).kind == EN_ALL && is_and) {
                        *kids.add(nk) = e;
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
                en_make(
                    p,
                    if is_and { EN_AND } else { EN_OR },
                    nk as c_int,
                    kids,
                    err,
                )
            }
            SQ_TERM | SQ_PREFIX => {
                let is_idx = if n.kind == SQ_TERM {
                    n.field != 0
                } else {
                    n.gram
                };
                if is_idx {
                    indexed_leaf(p, n, at, err)
                } else {
                    en_leaf(p, n, at, ptr::null(), n.field, err)
                }
            }
            _ => en_leaf(p, n, at, ptr::null(), n.field, err),
        }
    }
}

pub(super) unsafe fn complement_branch(
    n: *const CEvalNode,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `n` is valid.
    unsafe {
        status_ok(r3_host_check_stack(err))?;
        let node = &*n;
        match node.kind {
            EN_ALL => Ok(true),
            EN_NOT => Ok(!complement_branch(*node.child, err)?),
            EN_AND | EN_OR => {
                let is_or = node.kind == EN_OR;
                for i in 0..(node.nchild as usize) {
                    if complement_branch(*node.child.add(i), err)? == is_or {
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
    err: *mut SiftErrBuf,
    status: SiftStatus,
}

unsafe fn expand_add(
    e: &mut ExpandCtx,
    term: *const u8,
    len: c_int,
    info: &SiftTermInfo,
) -> Result<(), SiftStatus> {
    // SAFETY: allocates in `(*e.plan).mcxt`.
    unsafe {
        let mcxt = (*e.plan).mcxt;
        if e.n == e.cap {
            let ncap = (e.cap * 2).max(4);
            let bytes = (ncap as usize) * size_of::<CLeafTerm>();
            let mut nb: *mut c_void = ptr::null_mut();
            status_ok(if e.terms.is_null() {
                r3_host_alloc(mcxt, bytes, false, false, &raw mut nb, e.err)
            } else {
                r3_host_repalloc(e.terms.cast(), bytes, false, &raw mut nb, e.err)
            })?;
            e.terms = nb.cast();
            e.cap = ncap;
        }
        let slot = e.terms.add(e.n as usize);
        e.n += 1;
        ptr::write_bytes(slot, 0, 1);
        (*slot).len = len;
        (*slot).info = *info;
        let mut tbuf: *mut c_void = ptr::null_mut();
        status_ok(r3_host_alloc(
            mcxt,
            (len.max(0) as usize).max(1),
            false,
            false,
            &raw mut tbuf,
            e.err,
        ))?;
        if len > 0 {
            ptr::copy_nonoverlapping(term, tbuf.cast(), len as usize);
        }
        (*slot).term = tbuf.cast();
        if (info.flags & SIFT_TERM_INLINE) != 0 && info.pos_len > 0 {
            let mut pbuf: *mut c_void = ptr::null_mut();
            status_ok(r3_host_alloc(
                mcxt,
                info.pos_len as usize,
                false,
                false,
                &raw mut pbuf,
                e.err,
            ))?;
            ptr::copy_nonoverlapping(info.inline_pos, pbuf.cast(), info.pos_len as usize);
            (*slot).info.inline_pos = pbuf.cast();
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
    // SAFETY: `arg` points to `ExpandCtx`.
    unsafe {
        let e = &mut *arg.cast::<ExpandCtx>();
        if e.status != SiftStatus::Ok {
            return false;
        }
        if (e.n & 1023) == 0
            && let Err(st) = check_interrupts(e.err)
        {
            e.status = st;
            return false;
        }
        if len > 0 && *term == 0 {
            return true;
        }
        match eval_matcher_check(e.matcher, term, len, e.err) {
            Ok(true) => {}
            Ok(false) => return true,
            Err(st) => {
                e.status = st;
                return false;
            }
        }
        if !e.live_in.is_null() {
            let mut live = false;
            let st = sift_rs_r3_seg_term_live(e.live_in, info, &raw mut live, e.err);
            if st != SiftStatus::Ok {
                e.status = st;
                return false;
            }
            if !live {
                return true;
            }
        }
        let mut live_info = *info;
        if let Err(st) = seg_term_stats_rs(&mut *e.seg, &mut live_info, e.err) {
            e.status = st;
            return false;
        }
        if c_int::from(live_info.max_bound) < e.min_bound {
            e.left_out = e.left_out.max(live_info.max_bound);
            return true;
        }
        if e.n == e.limit {
            e.over = true;
            if !(*e.plan).capped || e.kind != SQ_PREFIX {
                return false;
            }
            let ndocs = (*e.plan).stats.ndocs.max(1.0);
            e.tail_none *= 1.0 - (f64::from(live_info.ldf) / ndocs).min(1.0);
            e.tail_postings += f64::from(live_info.ldf);
            e.tail_terms += 1.0;
            return true;
        }
        if let Err(st) = expand_add(e, term, len, &live_info) {
            e.status = st;
            return false;
        }
        true
    }
}

pub(crate) unsafe fn expand_bounded_rs(
    p: &mut CSiftPlan,
    l: &mut CEvalLeaf,
    s: usize,
    live_only: bool,
    limit: c_int,
    min_bound: c_int,
    left_out: Option<&mut u8>,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `p.seg[s]` and `l.node` are valid.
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
            err,
            status: SiftStatus::Ok,
        };
        if l.m.is_null() {
            let mut info = core::mem::zeroed::<SiftTermInfo>();
            let mut ok = false;
            status_ok(sift_rs_r3_seg_lookup(
                seg,
                (*l.node).text.cast(),
                (*l.node).textlen,
                &raw mut info,
                &raw mut ok,
                err,
            ))?;
            if ok {
                expand_add(&mut e, (*l.node).text.cast(), (*l.node).textlen, &info)?;
            }
        } else {
            let st = r3_eval_dict_scan_matcher(
                (*seg).dict,
                l.m,
                expand_visit_cb,
                (&raw mut e).cast(),
                err,
            );
            if e.status != SiftStatus::Ok {
                r3_seg_sr_release(&raw mut (*seg).sr);
                return Err(e.status);
            }
            if st != SiftStatus::Ok {
                r3_seg_sr_release(&raw mut (*seg).sr);
                return Err(st);
            }
        }
        r3_seg_sr_release(&raw mut (*seg).sr);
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
