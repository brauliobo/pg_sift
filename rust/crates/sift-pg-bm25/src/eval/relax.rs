use crate::SiftTermInfo;
use crate::eval_abi::{
    CEvalLeaf, CEvalNode, CLeafTerm, CPhraseCheck, CSiftIndexState, CSiftPlan, CSiftQNode, EN_ALL, EN_AND, EN_LEAF,
    EN_NOT, EN_NOTHING, EN_OR, SIFT_PREFIX_SEP, SQ_ALL, SQ_AND, SQ_NOT, SQ_NOTHING, SQ_OR, SQ_PHRASE, SQ_PREFIX,
    SQ_TERM, field_term_in,
};
use crate::host::{alloc_typed, check_interrupts_err, check_stack_err, host_grow_typed, pg_alloc_res};
use crate::liveness::{seg_lookup_rs, seg_term_live_rs, seg_term_stats_rs};
use crate::seg_abi::{CSiftSegment, SIFT_FIELD_BASE, SIFT_MAX_TERM_BYTES, SIFT_TERM_INLINE, seg_sr_release};
use crate::segment::open_segment;
use core::ffi::c_int;

use core::ptr;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};

#[repr(transparent)]
struct SyncEvalNode(CEvalNode);
unsafe impl Sync for SyncEvalNode {}
static NOTHING_NODE: SyncEvalNode =
    SyncEvalNode(CEvalNode { kind: EN_NOTHING, leaf: 0, nchild: 0, child: ptr::null_mut(), phrase: -1 });
static ALL_NODE: SyncEvalNode =
    SyncEvalNode(CEvalNode { kind: EN_ALL, leaf: 0, nchild: 0, child: ptr::null_mut(), phrase: -1 });
#[derive(Copy, Clone)]
pub(super) struct Place {
    pub(super) positive: bool,
    pub(super) required: bool,
}
pub(crate) fn state_segment(st: &mut CSiftIndexState, i: usize) -> Result<&mut CSiftSegment, SiftError> {
    unsafe {
        let slot = &mut opt_slice_mut(st.priv_segs, i + 1)[i];
        if slot.is_null() {
            let entry = &crate::dispatch::live::pg_dir_segs(&*st.dir)[i];
            *slot = open_segment(&*st.index, entry, &*st.mcxt, false)?;
        }
        Ok(&mut **slot)
    }
}
pub(super) unsafe fn en_make<'a>(
    cx: Option<&'a sift_abi::HostMemCtx>,
    kind: c_int,
    kids: &[&'a CEvalNode],
    leaf: c_int,
    phrase: c_int,
) -> Result<&'a CEvalNode, SiftError> {
    if let [one] = kids
        && kind != EN_NOT
        && phrase < 0
    {
        return Ok(one);
    }
    let node = if let [one] = kids
        && kind != EN_NOT
    {
        CEvalNode { phrase, ..**one }
    } else {
        let child = if kids.is_empty() { ptr::null_mut() } else { kids.as_ptr().cast_mut().cast() };
        CEvalNode { kind, leaf, nchild: kids.len() as c_int, child, phrase }
    };
    Ok(unsafe { alloc_typed::<CEvalNode>(cx, 1, false, false)? }[0].write(node))
}
unsafe fn en_leaf<'a>(
    cx: Option<&'a sift_abi::HostMemCtx>,
    p: &mut CSiftPlan,
    node: &CSiftQNode,
    at: Place,
    phrase: Option<&CSiftQNode>,
    field: u8,
) -> Result<&'a CEvalNode, SiftError> {
    unsafe {
        let n = en_make(cx, EN_LEAF, &[], p.nleaves, -1)?;
        if p.nleaves == p.maxleaves {
            let old = opt_slice_mut(p.leaves.cast(), p.maxleaves as usize);
            let grown = host_grow_typed::<CEvalLeaf>(p.mcxt.as_ref(), old, 8)?;
            p.leaves = grown.as_mut_ptr().cast();
            p.maxleaves = grown.len() as c_int;
        }
        let idx = p.nleaves as usize;
        let slot = &mut opt_slice_mut(p.leaves, p.maxleaves as usize)[idx];
        sift_pg_base::zero::zero_slice(slot, 1);
        slot.node = node;
        slot.field = field;
        slot.scoring = at.positive;
        slot.phrase = phrase.map_or(ptr::null(), ptr::from_ref);
        slot.optional = -1;
        if field != 0 && at.positive {
            p.fmask |= 1u32 << (field - 1);
        }
        p.rescore |= phrase.is_some() && at.positive && !at.required;

        p.nleaves += 1;
        Ok(n)
    }
}
unsafe fn term_leaf<'a>(
    cx: Option<&'a sift_abi::HostMemCtx>,
    p: &mut CSiftPlan,
    n: &CSiftQNode,
    text: &[u8],
    at: Place,
    phrase: Option<&CSiftQNode>,
) -> Result<&'a CEvalNode, SiftError> {
    unsafe {
        let t = &mut *alloc_typed::<CSiftQNode>(p.mcxt.as_ref(), 1, true, false)?.as_mut_ptr().cast::<CSiftQNode>();
        t.kind = SQ_TERM as i32;
        t.boost = n.boost;
        t.text = text.as_ptr().cast_mut().cast();
        t.textlen = text.len() as c_int;
        en_leaf(cx, p, t, at, phrase, n.field)
    }
}
unsafe fn indexed_leaf<'a>(
    cx: Option<&'a sift_abi::HostMemCtx>,
    p: &mut CSiftPlan,
    n: &CSiftQNode,
    at: Place,
) -> Result<&'a CEvalNode, SiftError> {
    let cap = ((n.textlen as usize) + 2).max(SIFT_MAX_TERM_BYTES + 1);
    unsafe {
        if n.kind == SQ_TERM as i32 {
            let word = opt_slice(n.text.cast(), n.textlen.max(0) as usize);
            let term = field_term_in(p.mcxt.as_ref(), n.field, word)?;
            return term_leaf(cx, p, n, term, at, None);
        }
        let term = pg_alloc_res(p.mcxt.as_ref(), cap, false, false)?.as_mut_ptr().cast::<u8>();
        let term_sl = opt_slice_mut(term, cap);
        let mut len = 0usize;
        if n.field != 0 {
            term_sl[len] = SIFT_FIELD_BASE + n.field - 1;
            len += 1;
        }
        term_sl[len] = SIFT_PREFIX_SEP;
        len += 1;
        sift_pg_base::guard::copy_opt(n.text.cast::<u8>(), term_sl[len..].as_mut_ptr(), n.textlen.max(0) as usize);
        let e = term_leaf(cx, p, n, &term_sl[..len + n.textlen as usize], at, None)?;
        let leaf_idx = e.leaf as usize;
        opt_slice_mut(p.leaves, p.nleaves as usize)[leaf_idx].gram = true;
        Ok(e)
    }
}
unsafe fn relax_phrase<'a>(
    cx: Option<&'a sift_abi::HostMemCtx>,
    p: &mut CSiftPlan,
    n: &CSiftQNode,
    at: Place,
    over: bool,
    positions: bool,
) -> Result<&'a CEvalNode, SiftError> {
    let nt = n.nterms.max(0) as usize;
    unsafe {
        let kids = alloc_typed::<*mut CEvalNode>(p.mcxt.as_ref(), nt.max(1), false, false)?
            .as_mut_ptr()
            .cast::<*mut CEvalNode>();
        let leaf = alloc_typed::<c_int>(p.mcxt.as_ref(), nt.max(1), false, false)?.as_mut_ptr().cast::<c_int>();
        let kids_sl = opt_slice_mut(kids, nt.max(1));
        let leaf_sl = opt_slice_mut(leaf, nt.max(1));
        let termlens = opt_slice(n.termlens, nt);
        let mut seen: std::collections::HashMap<&[u8], usize> = std::collections::HashMap::with_capacity(nt);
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
                let term = field_term_in(p.mcxt.as_ref(), n.field, bytes)?;
                term_leaf(cx, p, n, term, at, Some(n))?
            } else {
                term_leaf(cx, p, n, bytes, at, Some(n))?
            };
            kids_sl[nk] = ptr::from_ref(k).cast_mut();
            leaf_sl[i] = k.leaf;
            nk += 1;
        }
        let phrase = if positions && !at.required { p.nphr } else { -1 };
        let and = en_make(cx, EN_AND, opt_slice(kids.cast(), nk), -1, phrase)?;
        if !positions {
            return Ok(and);
        }
        if p.nphr == p.phrcap {
            let old = opt_slice_mut(p.phr.cast(), p.phrcap as usize);
            let grown = host_grow_typed::<CPhraseCheck>(p.mcxt.as_ref(), old, 4)?;
            p.phr = grown.as_mut_ptr().cast();
            p.phrcap = grown.len() as c_int;
        }
        let ph_idx = p.nphr;
        opt_slice_mut(p.phr, p.phrcap as usize)[ph_idx as usize] = CPhraseCheck {
            nterms: n.nterms,
            leaf,
            order: ptr::null_mut(),
            offs: n.offs,
            required: at.required,
            exclude: !over,
            node: ptr::from_ref(and).cast_mut(),
        };
        if !at.required {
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
pub(super) unsafe fn relax<'a>(
    cx: Option<&'a sift_abi::HostMemCtx>,
    p: &mut CSiftPlan,
    n: &CSiftQNode,
    over: bool,
    at: Place,
    sure: bool,
) -> Result<&'a CEvalNode, SiftError> {
    unsafe {
        check_stack_err()?;

        match n.kind as u32 {
            SQ_NOTHING => Ok(&NOTHING_NODE.0),
            SQ_ALL => Ok(&ALL_NODE.0),
            SQ_NOT => {
                let e = relax(cx, p, &**n.child, !over, Place { positive: false, required: false }, sure)?;
                let e_kind = e.kind;
                if e_kind == EN_NOTHING {
                    Ok(&ALL_NODE.0)
                } else if e_kind == EN_ALL {
                    Ok(&NOTHING_NODE.0)
                } else {
                    let kid = alloc_typed::<*mut CEvalNode>(p.mcxt.as_ref(), 1, false, false)?
                        .as_mut_ptr()
                        .cast::<*mut CEvalNode>();
                    *kid = ptr::from_ref(e).cast_mut();
                    en_make(cx, EN_NOT, opt_slice(kid.cast(), 1), -1, -1)
                }
            }
            SQ_PHRASE => {
                if sure {
                    if over { relax_phrase(cx, p, n, at, over, false) } else { Ok(&NOTHING_NODE.0) }
                } else {
                    p.recheck |= !(at.required && at.positive);
                    relax_phrase(cx, p, n, at, over, true)
                }
            }
            SQ_AND | SQ_OR => {
                let is_and = n.kind == SQ_AND as i32;
                let nch = n.nchild.max(0) as usize;
                let kids = alloc_typed::<*mut CEvalNode>(p.mcxt.as_ref(), nch.max(1), false, false)?
                    .as_mut_ptr()
                    .cast::<*mut CEvalNode>();
                let kids_sl = opt_slice_mut(kids, nch.max(1));
                let (mut nk, mut any_all) = (0usize, false);
                for &ch in opt_slice(n.child, nch) {
                    let e = relax(
                        cx,
                        p,
                        &*ch,
                        over,
                        Place { positive: at.positive, required: at.required && is_and },
                        sure,
                    )?;
                    let e_kind = e.kind;
                    if e_kind == EN_NOTHING && is_and {
                        return Ok(&NOTHING_NODE.0);
                    }
                    any_all |= e_kind == EN_ALL;
                    if e_kind != EN_NOTHING && !(e_kind == EN_ALL && is_and) {
                        kids_sl[nk] = ptr::from_ref(e).cast_mut();
                        nk += 1;
                    }
                }
                if nk == 0 {
                    return Ok(if is_and && any_all { &ALL_NODE.0 } else { &NOTHING_NODE.0 });
                }
                en_make(cx, if is_and { EN_AND } else { EN_OR }, opt_slice(kids.cast(), nk), -1, -1)
            }
            SQ_TERM | SQ_PREFIX => {
                let is_idx = if n.kind == SQ_TERM as i32 { n.field != 0 } else { n.gram };
                if is_idx { indexed_leaf(cx, p, n, at) } else { en_leaf(cx, p, n, at, None, n.field) }
            }
            _ => en_leaf(cx, p, n, at, None, n.field),
        }
    }
}
pub(super) unsafe fn complement_branch(node: &CEvalNode) -> Result<bool, SiftError> {
    unsafe {
        check_stack_err()?;

        match node.kind {
            EN_ALL => Ok(true),
            EN_NOT => Ok(!complement_branch(&**node.child)?),
            EN_AND | EN_OR => {
                let is_or = node.kind == EN_OR;
                for &ch in opt_slice(node.child, node.nchild.max(0) as usize) {
                    if complement_branch(&*ch)? == is_or {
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
    mcxt: *mut sift_abi::HostMemCtx,
    capped: bool,
    ndocs: f64,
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
}
unsafe fn expand_add(e: &mut ExpandCtx, term: &[u8], info: &SiftTermInfo) -> Result<(), SiftError> {
    unsafe {
        let mcxt = e.mcxt;
        if e.n == e.cap {
            let old = opt_slice_mut(e.terms.cast(), e.cap as usize);
            let grown = host_grow_typed::<CLeafTerm>(mcxt.as_ref(), old, 4)?;
            e.terms = grown.as_mut_ptr().cast();
            e.cap = grown.len() as c_int;
        }
        let idx = e.n as usize;
        e.n += 1;
        let slot = &mut opt_slice_mut(e.terms, e.cap as usize)[idx];
        sift_pg_base::zero::zero_slice(slot, 1);
        slot.len = term.len() as c_int;
        slot.info = *info;
        let tbuf = pg_alloc_res(mcxt.as_ref(), term.len(), false, false)?;
        tbuf[..term.len()].write_copy_of_slice(term);
        slot.term = tbuf.as_mut_ptr().cast();
        if (info.flags & SIFT_TERM_INLINE) != 0 && info.pos_len > 0 {
            let pbuf = pg_alloc_res(mcxt.as_ref(), info.pos_len as usize, false, false)?.as_mut_ptr().cast::<u8>();
            sift_pg_base::guard::copy_opt(info.inline_pos, pbuf, info.pos_len as usize);
            slot.info.inline_pos = pbuf;
        }
    }
    Ok(())
}
unsafe fn expand_visit(e: &mut ExpandCtx, term: &[u8], info: &SiftTermInfo) -> Result<bool, SiftError> {
    unsafe {
        if (e.n & 1023) == 0 {
            check_interrupts_err()?;
        }
        if !e.live_in.is_null() && !seg_term_live_rs(&mut *e.live_in, info)? {
            return Ok(true);
        }
        let mut live_info = *info;
        seg_term_stats_rs(&mut *e.seg, &mut live_info)?;
        if c_int::from(live_info.max_bound) < e.min_bound {
            e.left_out = e.left_out.max(live_info.max_bound);
            return Ok(true);
        }
        if e.n == e.limit {
            e.over = true;
            if !e.capped || e.kind != SQ_PREFIX as i32 {
                return Ok(false);
            }
            let ndocs = e.ndocs.max(1.0);
            e.tail_none *= 1.0 - (f64::from(live_info.ldf) / ndocs).min(1.0);
            e.tail_postings += f64::from(live_info.ldf);
            e.tail_terms += 1.0;
            return Ok(true);
        }
        expand_add(e, term, &live_info)?;
        Ok(true)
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
        let seg = p.segments.get_mut(s);
        let mut e = ExpandCtx {
            mcxt: p.mcxt,
            capped: p.capped,
            ndocs: p.stats.ndocs,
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
        };
        if l.m.is_null() {
            let term = crate::guard::opt_slice((*l.node).text.cast(), (*l.node).textlen.max(0) as usize);
            if let Some(info) = seg_lookup_rs(&mut *seg, term)? {
                expand_add(&mut e, opt_slice((*l.node).text.cast(), (*l.node).textlen.max(0) as usize), &info)?;
            }
        } else {
            let scanned = (*seg).dict_mut().scan_matcher(&*l.m, |term, info| expand_visit(&mut e, term, info));
            if scanned.is_err() {
                seg_sr_release(&mut (*seg).sr);
            }
            scanned?;
        }
        seg_sr_release(&mut (*seg).sr);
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
