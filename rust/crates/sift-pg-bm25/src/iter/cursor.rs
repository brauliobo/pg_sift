use crate::eval_abi::{
    CEvalNode, CIterCurs, CSegCurs, CSiftPlan, EN_ALL, EN_AND, EN_LEAF, EN_NOT, EN_NOTHING, EN_OR,
    eval_andnot_cursor, eval_cs_append, eval_op_cursor, eval_phrase_cursor,
    eval_post_open_blob_or_seg,
};
use crate::host::{alloc_typed, check_stack_err, res_to_status};
use crate::views::{Bm25PlanView, EvalNodeView};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::host_result;
unsafe fn leaf_cursor_rs(
    p: &mut CSiftPlan,
    s: usize,
    leaf_idx: usize,
    cs: *mut CSegCurs,
    ic: *const CIterCurs,
    cx: *mut HostMemCtx,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: caller guarantees `p`, `cs`, `ic`, and `cx` are valid.
    unsafe {
        let pv = Bm25PlanView::from_ref(p);
        let lv = pv.leaf_view(leaf_idx).unwrap_or_else(|| {
            crate::views::EvalLeafView::from_ref(
                &opt_slice(p.leaves, leaf_idx + 1)[leaf_idx],
                pv.segs.len(),
            )
        });
        let terms_slice = lv.seg_terms(s);
        let nt = terms_slice.len();
        let alloc_n = nt.max(1);
        let kid = alloc_typed::<*mut c_void>(cx, alloc_n, false, false)?;
        let pc = alloc_typed::<*mut c_void>(cx, alloc_n, false, false)?;
        let kid_sl = opt_slice_mut(kid, nt);
        let pc_sl = opt_slice_mut(pc, nt);
        let narrowed = !cs.is_null() && !(&*cs).leafor.is_null() && lv.raw.scoring && nt > 1;
        let seg = pv.segs[s];
        for ((t, pc_slot), kid_slot) in terms_slice
            .iter()
            .zip(pc_sl.iter_mut())
            .zip(kid_sl.iter_mut())
        {
            let pci = eval_post_open_blob_or_seg(seg, &raw const t.info, t.blob, cx);
            *pc_slot = pci;
            *kid_slot = crate::posting_api::sift_post_cursor(pci.cast()).cast();
            if !cs.is_null() && !narrowed {
                eval_cs_append(&raw mut (&mut *cs).posting, pci, cx)?;
            }
        }
        let mut orc = ptr::null_mut();
        if nt > 0 {
            host_result!(eval_op_cursor(cs, cx, EN_OR, kid, nt as i32, &raw mut orc))?;
        }
        if !cs.is_null() && !(&*cs).leafpc.is_null() {
            opt_slice_mut((&*cs).leafpc, leaf_idx + 1)[leaf_idx] = pc;
        } else if !ic.is_null() {
            opt_slice_mut((&*ic).leafpc, leaf_idx + 1)[leaf_idx] = pc;
        }
        if narrowed {
            opt_slice_mut((&*cs).leafor, leaf_idx + 1)[leaf_idx] = orc;
        }
        Ok(orc)
    }
}
unsafe fn all_cursor_rs(
    p: &mut CSiftPlan,
    s: usize,
    cs: *mut CSegCurs,
    cx: *mut HostMemCtx,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let mut c = ptr::null_mut();
        let seg = opt_slice(p.seg, p.nsegs.max(0) as usize)[s];
        host_result!(crate::seg_live_api::seg_live_cursor_new_rs(
            seg, cx, &raw mut c
        ))?;
        if !cs.is_null() {
            eval_cs_append(&raw mut (&mut *cs).ops, c, cx)?;
        }
        Ok(c)
    }
}
#[allow(clippy::too_many_arguments)]
unsafe fn make_phrase_cursor_rs(
    p: &mut CSiftPlan,
    s: c_int,
    ph: c_int,
    kid: *mut c_void,
    cs: *mut CSegCurs,
    ic: *const CIterCurs,
    cx: *mut HostMemCtx,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let c = eval_phrase_cursor(p, s, ph, kid, ic, cx);
        if !cs.is_null() && !c.is_null() && c != kid {
            eval_cs_append(&raw mut (&mut *cs).ops, c, cx)?;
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
    cx: *mut HostMemCtx,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: caller guarantees `p`, `n`, `cs`, `ic`, and `cx` are valid.
    unsafe {
        check_stack_err()?;
        let Some(nv) = EvalNodeView::from_raw(n) else {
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
            let mut out = ptr::null_mut();
            host_result!(eval_andnot_cursor(cs, cx, all, c, &raw mut out))?;
            return Ok(out);
        }
        if nv.kind() == EN_LEAF {
            let lc = leaf_cursor_rs(p, s, nv.leaf(), cs, ic, cx)?;
            if nv.phrase() < 0 {
                return Ok(lc);
            }
            return make_phrase_cursor_rs(p, s as i32, nv.phrase(), lc, cs, ic, cx);
        }
        let nch = nv.children.len();
        let pos = alloc_typed::<*mut c_void>(cx, nch + 1, false, false)?;
        let neg = alloc_typed::<*mut c_void>(cx, nch.max(1), false, false)?;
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
        let mut c = ptr::null_mut();
        host_result!(eval_op_cursor(
            cs,
            cx,
            nv.kind(),
            pos,
            npos as i32,
            &raw mut c
        ))?;
        if nv.phrase() >= 0 {
            c = make_phrase_cursor_rs(p, s as i32, nv.phrase(), c, cs, ic, cx)?;
        }
        if nneg > 0 {
            let mut neg_or = ptr::null_mut();
            host_result!(eval_op_cursor(
                cs,
                cx,
                EN_OR,
                neg,
                nneg as i32,
                &raw mut neg_or
            ))?;
            let mut out = ptr::null_mut();
            host_result!(eval_andnot_cursor(cs, cx, c, neg_or, &raw mut out))?;
            c = out;
        }
        Ok(c)
    }
}
/* ---- C-ABI entrypoints ---- */
pub unsafe fn sift_rs_r3_seg_rank_cursor(
    p: *mut CSiftPlan,
    s: c_int,
    cs: *mut CSegCurs,
    ic: *const CIterCurs,
    cx: *mut HostMemCtx,
    out: *mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        res_to_status(
            (|| -> Result<(), SiftError> {
                let plan = &mut *p;
                let root = seg_cursor_rs(plan, s as usize, plan.root, cs, ic, cx)?;
                if root.is_null() || plan.score_root.is_null() {
                    *out = root;
                    return Ok(());
                }
                let cs_ref = &mut *cs;
                let mut guard = CSegCurs {
                    posting: cs_ref.posting,
                    ops: cs_ref.ops,
                    leafpc: ptr::null_mut(),
                    leafor: ptr::null_mut(),
                };
                let kids = alloc_typed::<*mut c_void>(cx, 2, false, false)?;
                let kids_sl = opt_slice_mut(kids, 2);
                kids_sl[0] = root;
                let sc = seg_cursor_rs(
                    plan,
                    s as usize,
                    plan.score_root,
                    &raw mut guard,
                    ptr::null(),
                    cx,
                )?;
                kids_sl[1] = sc;
                cs_ref.ops = guard.ops;
                cs_ref.posting = guard.posting;
                if sc.is_null() {
                    *out = ptr::null_mut();
                    return Ok(());
                }
                host_result!(eval_op_cursor(cs, cx, EN_AND, kids, 2, out))
            })(),
            err,
        )
    }
}
