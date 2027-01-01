use crate::SiftCur;
use crate::cursor_ops::Op;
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
unsafe fn leaf_cursor_rs(
    p: &mut CSiftPlan,
    s: usize,
    leaf_idx: usize,
    cs: *mut CSegCurs,
    ic: *const CIterCurs,
    cx: Option<&HostMemCtx>,
) -> Result<*mut SiftCur, SiftError> {
    // SAFETY: caller guarantees `p`, `cs`, `ic`, and `cx` are valid.
    unsafe {
        let l = &opt_slice(p.leaves, p.nleaves as usize)[leaf_idx];
        let lv = crate::views::EvalLeafView::from_ref(l, p.segments.len());
        let terms_slice = lv.seg_terms(s);
        let nt = terms_slice.len();
        let alloc_n = nt.max(1);
        let kid = alloc_typed::<*mut SiftCur>(cx, alloc_n, false, false)?;
        let pc = alloc_typed::<*mut c_void>(cx, alloc_n, false, false)?;
        let kid_sl = opt_slice_mut(kid, nt);
        let pc_sl = opt_slice_mut(pc, nt);
        let narrowed = !cs.is_null() && !(&*cs).leafor.is_null() && lv.raw.scoring && nt > 1;
        let seg = p.segments.get_mut(s);
        for ((t, pc_slot), kid_slot) in terms_slice.iter().zip(pc_sl.iter_mut()).zip(kid_sl.iter_mut()) {
            let mut posting = eval_post_open_blob_or_seg(seg, t, cx);
            let pc = ptr::from_mut(posting.write());
            *pc_slot = pc.cast();
            *kid_slot = &raw mut (*pc).cur;
            if !cs.is_null() && !narrowed {
                (*cs).posting.push(posting);
            }
        }
        let mut orc = ptr::null_mut();
        if nt > 0 {
            orc = eval_op_cursor(cs.as_mut(), cx, Op::Or, opt_slice_mut(kid.cast(), nt))?.0.as_ptr();
        }
        if !cs.is_null() && !(&*cs).leafpc.is_null() {
            opt_slice_mut((&*cs).leafpc, leaf_idx + 1)[leaf_idx] = pc;
        } else if !ic.is_null() {
            opt_slice_mut((&*ic).leafpc, leaf_idx + 1)[leaf_idx] = pc;
        }
        if narrowed {
            opt_slice_mut((&*cs).leafor, leaf_idx + 1)[leaf_idx] = orc.cast();
        }
        Ok(orc)
    }
}
unsafe fn all_cursor_rs(
    p: &mut CSiftPlan,
    s: usize,
    cs: *mut CSegCurs,
    cx: Option<&HostMemCtx>,
) -> Result<*mut SiftCur, SiftError> {
    unsafe {
        let seg = p.segments.get_mut(s);
        let c = crate::seg_live_api::seg_live_cursor_new_rs(seg, cx)?;
        if !cs.is_null() {
            (*cs).track(&mut *c);
        }
        Ok(c)
    }
}
#[allow(clippy::too_many_arguments)]
unsafe fn make_phrase_cursor_rs(
    p: &mut CSiftPlan,
    s: c_int,
    ph: c_int,
    kid: *mut SiftCur,
    cs: *mut CSegCurs,
    ic: *const CIterCurs,
    cx: Option<&HostMemCtx>,
) -> Result<*mut SiftCur, SiftError> {
    unsafe {
        let c = crate::phrase_api::phrase_cursor(p, s, ph, kid, ic, cx);
        if !cs.is_null() && !c.is_null() && c != kid {
            (*cs).track(&mut *c);
        }
        Ok(c)
    }
}
pub(crate) unsafe fn seg_cursor_rs(
    p: &mut CSiftPlan,
    s: usize,
    n: *const CEvalNode,
    cs: *mut CSegCurs,
    ic: *const CIterCurs,
    cx: Option<&HostMemCtx>,
) -> Result<*mut SiftCur, SiftError> {
    // SAFETY: caller guarantees `p`, `n`, `cs`, `ic`, and `cx` are valid.
    unsafe {
        check_stack_err()?;
        let Some(nv) = EvalNodeView::from_raw(n.as_ref()) else {
            return Ok(ptr::null_mut());
        };
        if nv.kind() == EN_NOTHING {
            return Ok(ptr::null_mut());
        }
        if nv.kind() == EN_ALL {
            return all_cursor_rs(p, s, cs, cx);
        }
        if nv.kind() == EN_NOT {
            let c = seg_cursor_rs(p, s, nv.children[0], cs, ic, cx)?;
            let all = all_cursor_rs(p, s, cs, cx)?;
            if c.is_null() {
                return Ok(all);
            }
            return Ok(eval_andnot_cursor(cs.as_mut(), cx, &mut *all, &mut *c)?.0.as_ptr());
        }
        if nv.kind() == EN_LEAF {
            let lc = leaf_cursor_rs(p, s, nv.leaf(), cs, ic, cx)?;
            if nv.phrase() < 0 {
                return Ok(lc);
            }
            return make_phrase_cursor_rs(p, s as i32, nv.phrase(), lc, cs, ic, cx);
        }
        let nch = nv.children.len();
        let pos = alloc_typed::<*mut SiftCur>(cx, nch + 1, false, false)?;
        let neg = alloc_typed::<*mut SiftCur>(cx, nch.max(1), false, false)?;
        let pos_sl = opt_slice_mut(pos, nch + 1);
        let neg_sl = opt_slice_mut(neg, nch.max(1));
        let (mut npos, mut nneg, mut dead, mut required) = (0usize, 0usize, false, false);
        for &k in nv.children {
            let kr = &*k;
            let isnot = kr.kind == EN_NOT && nv.kind() == EN_AND;
            required |= nv.kind() == EN_AND && !isnot;
            let c = seg_cursor_rs(p, s, if isnot { *kr.child } else { k }, cs, ic, cx)?;
            if c.is_null() && nv.kind() == EN_AND && !isnot {
                if cs.is_null() {
                    return Ok(ptr::null_mut());
                }
                dead = true;
            }
            if !c.is_null() {
                if isnot {
                    neg_sl[nneg] = c;
                    nneg += 1;
                } else {
                    pos_sl[npos] = c;
                    npos += 1;
                }
            }
        }
        if nv.kind() == EN_AND && !required && !dead {
            pos_sl[npos] = all_cursor_rs(p, s, cs, cx)?;
            npos += 1;
        }
        if npos == 0 || dead {
            return Ok(ptr::null_mut());
        }
        let op = if nv.kind() == EN_AND { Op::And } else { Op::Or };
        let mut c = eval_op_cursor(cs.as_mut(), cx, op, opt_slice_mut(pos.cast(), npos))?.0.as_ptr();
        if nv.phrase() >= 0 {
            c = make_phrase_cursor_rs(p, s as i32, nv.phrase(), c, cs, ic, cx)?;
        }
        if nneg > 0 && !c.is_null() {
            let mut neg_or = eval_op_cursor(cs.as_mut(), cx, Op::Or, opt_slice_mut(neg.cast(), nneg))?;
            c = eval_andnot_cursor(cs.as_mut(), cx, &mut *c, neg_or.write())?.0.as_ptr();
        }
        Ok(c)
    }
}
pub(crate) unsafe fn rank_cursor(
    plan: &mut CSiftPlan,
    s: usize,
    cs: &mut CSegCurs,
    ic: Option<&CIterCurs>,
    cx: Option<&HostMemCtx>,
) -> Result<crate::cursor_ops::CursorLink, SiftError> {
    unsafe {
        let mut root = seg_cursor_rs(plan, s, plan.root, cs, ic.map_or(ptr::null(), ptr::from_ref), cx)?;
        if !root.is_null() && !plan.score_root.is_null() {
            let mut guard = cs.take_cursors();
            let sc = seg_cursor_rs(plan, s, plan.score_root, &raw mut guard, ptr::null(), cx)?;
            cs.restore_cursors(guard);
            if sc.is_null() {
                return Ok(Default::default());
            }
            let kids = alloc_typed::<*mut SiftCur>(cx, 2, false, false)?;
            opt_slice_mut(kids, 2).copy_from_slice(&[root, sc]);
            root = eval_op_cursor(Some(cs), cx, Op::And, opt_slice_mut(kids.cast(), 2))?.0.as_ptr();
        }
        Ok(crate::cursor_ops::CursorLink::bind(root.as_mut()))
    }
}
