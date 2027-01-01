use crate::SiftCur;
use crate::cursor_ops::{CurRef, Op, PostingCursorRef};
use crate::eval_abi::{
    CEvalNode, CIterCurs, CSegCurs, CSiftPlan, EN_ALL, EN_AND, EN_LEAF, EN_NOT, EN_NOTHING, eval_andnot_cursor,
    eval_op_cursor, eval_post_open_blob_or_seg,
};
use crate::host::{alloc_typed, check_stack_err};
use crate::views::EvalNodeView;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
unsafe fn leaf_cursor_rs<'a>(
    p: &mut CSiftPlan,
    s: usize,
    leaf_idx: usize,
    mut cs: Option<&mut CSegCurs<'a>>,
    ic: Option<&CIterCurs<'a>>,
    cx: Option<&'a HostMemCtx>,
) -> Result<Option<PostingCursorRef<'a>>, SiftError> {
    // SAFETY: caller guarantees `p`, `cs`, `ic`, and `cx` are valid.
    unsafe {
        let l = &opt_slice(p.leaves, p.nleaves as usize)[leaf_idx];
        let lv = crate::views::EvalLeafView::from_ref(l, p.segments.len());
        let terms_slice = lv.seg_terms(s);
        let nt = terms_slice.len();
        let alloc_n = nt.max(1);
        let kid = alloc_typed::<*mut SiftCur<'_>>(cx, alloc_n, false, false)?.as_mut_ptr().cast::<*mut SiftCur<'_>>();
        let pc = alloc_typed::<*mut c_void>(cx, alloc_n, false, false)?.as_mut_ptr().cast::<*mut c_void>();
        let kid_sl = opt_slice_mut(kid, nt);
        let pc_sl = opt_slice_mut(pc, nt);
        let narrowed = cs.as_ref().is_some_and(|cs| !cs.leafor.is_null()) && lv.raw.scoring && nt > 1;
        let seg = p.segments.get_mut(s);
        for ((t, pc_slot), kid_slot) in terms_slice.iter().zip(pc_sl.iter_mut()).zip(kid_sl.iter_mut()) {
            let mut posting = eval_post_open_blob_or_seg(seg, t, cx);
            let pc = ptr::from_mut(posting.write());
            *pc_slot = pc.cast();
            *kid_slot = &raw mut (*pc).cur;
            if let Some(cs) = cs.as_deref_mut().filter(|_| !narrowed) {
                cs.posting.push(posting);
            }
        }
        let orc = if nt > 0 {
            Some(eval_op_cursor(cs.as_deref_mut(), cx, Op::Or, opt_slice_mut(kid.cast(), nt))?)
        } else {
            None
        };
        if let Some(cs) = cs.as_ref().filter(|cs| !cs.leafpc.is_null()) {
            opt_slice_mut(cs.leafpc, leaf_idx + 1)[leaf_idx] = pc;
        } else if let Some(ic) = ic {
            opt_slice_mut(ic.leafpc, leaf_idx + 1)[leaf_idx] = pc;
        }
        if let (Some(cs), Some(cur)) = (cs, orc)
            && narrowed
        {
            opt_slice_mut(cs.leafor, leaf_idx + 1)[leaf_idx] = cur.0.as_ptr().cast();
        }
        Ok(orc)
    }
}
unsafe fn all_cursor_rs<'a>(
    p: &mut CSiftPlan,
    s: usize,
    cs: Option<&mut CSegCurs<'a>>,
    cx: Option<&'a HostMemCtx>,
) -> Result<PostingCursorRef<'a>, SiftError> {
    unsafe {
        let seg = p.segments.get_mut(s);
        let c = crate::seg_live_api::seg_live_cursor_new_rs(seg, cx)?;
        if let Some(cs) = cs {
            cs.track(c);
        }
        Ok(CurRef(core::cell::Cell::from_mut(c)))
    }
}
#[allow(clippy::too_many_arguments)]
unsafe fn make_phrase_cursor_rs<'a>(
    p: &mut CSiftPlan,
    s: c_int,
    ph: c_int,
    kid: Option<PostingCursorRef<'a>>,
    cs: Option<&mut CSegCurs<'a>>,
    ic: Option<&CIterCurs<'a>>,
    cx: Option<&'a HostMemCtx>,
) -> Result<Option<PostingCursorRef<'a>>, SiftError> {
    unsafe {
        let mut c = crate::phrase_api::phrase_cursor(p, s, ph, kid, ic, cx);
        if let (Some(cs), Some(cur)) = (cs, c.as_mut())
            && kid.is_none_or(|k| !ptr::eq(cur.0, k.0))
        {
            cs.track(cur.write());
        }
        Ok(c)
    }
}
pub(crate) unsafe fn seg_cursor_rs<'a>(
    p: &mut CSiftPlan,
    s: usize,
    n: Option<&CEvalNode>,
    mut cs: Option<&mut CSegCurs<'a>>,
    ic: Option<&CIterCurs<'a>>,
    cx: Option<&'a HostMemCtx>,
) -> Result<Option<PostingCursorRef<'a>>, SiftError> {
    // SAFETY: caller guarantees `p`, `n`, `cs`, `ic`, and `cx` are valid.
    unsafe {
        check_stack_err()?;
        let Some(nv) = EvalNodeView::from_raw(n) else {
            return Ok(None);
        };
        if nv.kind() == EN_NOTHING {
            return Ok(None);
        }
        if nv.kind() == EN_ALL {
            return all_cursor_rs(p, s, cs, cx).map(Some);
        }
        if nv.kind() == EN_NOT {
            let c = seg_cursor_rs(p, s, nv.children[0].as_ref(), cs.as_deref_mut(), ic, cx)?;
            let all = all_cursor_rs(p, s, cs.as_deref_mut(), cx)?;
            let Some(c) = c else { return Ok(Some(all)) };
            return eval_andnot_cursor(cs, cx, all, c).map(Some);
        }
        if nv.kind() == EN_LEAF {
            let lc = leaf_cursor_rs(p, s, nv.leaf(), cs.as_deref_mut(), ic, cx)?;
            if nv.phrase() < 0 {
                return Ok(lc);
            }
            return make_phrase_cursor_rs(p, s as i32, nv.phrase(), lc, cs, ic, cx);
        }
        let nch = nv.children.len();
        let pos = alloc_typed::<*mut SiftCur<'_>>(cx, nch + 1, false, false)?.as_mut_ptr().cast::<*mut SiftCur<'_>>();
        let neg =
            alloc_typed::<*mut SiftCur<'_>>(cx, nch.max(1), false, false)?.as_mut_ptr().cast::<*mut SiftCur<'_>>();
        let pos_sl = opt_slice_mut(pos, nch + 1);
        let neg_sl = opt_slice_mut(neg, nch.max(1));
        let (mut npos, mut nneg, mut dead, mut required) = (0usize, 0usize, false, false);
        for &k in nv.children {
            let kr = &*k;
            let isnot = kr.kind == EN_NOT && nv.kind() == EN_AND;
            required |= nv.kind() == EN_AND && !isnot;
            let c =
                seg_cursor_rs(p, s, if isnot { (*kr.child).as_ref() } else { Some(kr) }, cs.as_deref_mut(), ic, cx)?;
            if c.is_none() && nv.kind() == EN_AND && !isnot {
                if cs.is_none() {
                    return Ok(None);
                }
                dead = true;
            }
            if let Some(c) = c {
                if isnot {
                    neg_sl[nneg] = c.0.as_ptr();
                    nneg += 1;
                } else {
                    pos_sl[npos] = c.0.as_ptr();
                    npos += 1;
                }
            }
        }
        if nv.kind() == EN_AND && !required && !dead {
            pos_sl[npos] = all_cursor_rs(p, s, cs.as_deref_mut(), cx)?.0.as_ptr();
            npos += 1;
        }
        if npos == 0 || dead {
            return Ok(None);
        }
        let op = if nv.kind() == EN_AND { Op::And } else { Op::Or };
        let mut c = Some(eval_op_cursor(cs.as_deref_mut(), cx, op, opt_slice_mut(pos.cast(), npos))?);
        if nv.phrase() >= 0 {
            c = make_phrase_cursor_rs(p, s as i32, nv.phrase(), c, cs.as_deref_mut(), ic, cx)?;
        }
        if nneg > 0
            && let Some(keep) = c
        {
            let neg_or = eval_op_cursor(cs.as_deref_mut(), cx, Op::Or, opt_slice_mut(neg.cast(), nneg))?;
            c = Some(eval_andnot_cursor(cs, cx, keep, neg_or)?);
        }
        Ok(c)
    }
}
pub(crate) unsafe fn rank_cursor<'a>(
    plan: &mut CSiftPlan,
    s: usize,
    cs: &mut CSegCurs<'a>,
    ic: Option<&CIterCurs<'a>>,
    cx: Option<&'a HostMemCtx>,
) -> Result<crate::cursor_ops::CursorLink<'a>, SiftError> {
    unsafe {
        let Some(mut root) = seg_cursor_rs(plan, s, plan.root.as_ref(), Some(cs), ic, cx)? else {
            return Ok(Default::default());
        };
        if let Some(score) = plan.score_root.as_ref() {
            let mut guard = cs.take_cursors();
            let sc = seg_cursor_rs(plan, s, Some(score), Some(&mut guard), None, cx)?;
            cs.restore_cursors(guard);
            let Some(sc) = sc else { return Ok(Default::default()) };
            let kids = alloc_typed::<[PostingCursorRef<'_>; 2]>(cx, 1, false, false)?;
            root = eval_op_cursor(Some(cs), cx, Op::And, kids[0].write([root, sc]))?;
        }
        Ok(crate::cursor_ops::CursorLink::bind(Some(root.write())))
    }
}
