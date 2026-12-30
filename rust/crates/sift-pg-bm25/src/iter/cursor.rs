use crate::eval_abi::{
    CEvalNode, CIterCurs, CSegCurs, CSiftPlan, EN_ALL, EN_AND, EN_LEAF, EN_NOT, EN_NOTHING, EN_OR,
    eval_andnot_cursor, eval_cs_append, eval_op_cursor, eval_phrase_cursor,
    eval_post_open_blob_or_seg,
};
use crate::host::{pg_alloc, pg_check_stack};
use crate::status::status_ok;
use crate::views::{Bm25PlanView, EvalNodeView};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
unsafe fn leaf_cursor_rs(
    p: &mut CSiftPlan,
    s: usize,
    leaf_idx: usize,
    cs: *mut CSegCurs,
    ic: *const CIterCurs,
    cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    // SAFETY: caller guarantees `p`, `cs`, `ic`, `cx`, and `err` are valid.
    unsafe {
        let pv = Bm25PlanView::from_ref(p);
        let lv = pv.leaf_view(leaf_idx).unwrap_or_else(|| {
            crate::views::EvalLeafView::from_ref(&*p.leaves.add(leaf_idx), pv.segs.len())
        });
        let terms_slice = lv.seg_terms(s);
        let nt = terms_slice.len();
        let alloc_n = nt.max(1);
        let kid = crate::host::host_alloc_typed::<*mut c_void>(cx, alloc_n, false, false, err)?;
        let pc = crate::host::host_alloc_typed::<*mut c_void>(cx, alloc_n, false, false, err)?;
        let narrowed = !cs.is_null() && !(*cs).leafor.is_null() && lv.raw.scoring && nt > 1;
        let seg = pv.segs[s];
        for (i, t) in terms_slice.iter().enumerate() {
            let pci = eval_post_open_blob_or_seg(seg, &raw const t.info, t.blob, cx);
            *pc.add(i) = pci;
            *kid.add(i) = crate::posting_api::sift_post_cursor(pci.cast()).cast();
            if !cs.is_null() && !narrowed {
                crate::host::res_val_to_status(
                    eval_cs_append(&raw mut (*cs).posting, pci, cx),
                    err,
                )?;
            }
        }
        let mut orc = ptr::null_mut();
        if nt > 0 {
            status_ok(eval_op_cursor(
                cs,
                cx,
                EN_OR,
                kid,
                nt as i32,
                &raw mut orc,
                err,
            ))?;
        }
        if !cs.is_null() && !(*cs).leafpc.is_null() {
            *(*cs).leafpc.add(leaf_idx) = pc;
        } else if !ic.is_null() {
            *(*ic).leafpc.add(leaf_idx) = pc;
        }
        if narrowed {
            *(*cs).leafor.add(leaf_idx) = orc;
        }
        Ok(orc)
    }
}
unsafe fn all_cursor_rs(
    p: &mut CSiftPlan,
    s: usize,
    cs: *mut CSegCurs,
    cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    unsafe {
        let mut c = ptr::null_mut();
        status_ok(crate::seg_live_api::seg_live_cursor_new_rs(
            *p.seg.add(s),
            cx,
            &raw mut c,
            err,
        ))?;
        if !cs.is_null() {
            crate::host::res_val_to_status(eval_cs_append(&raw mut (*cs).ops, c, cx), err)?;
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
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    unsafe {
        let c = eval_phrase_cursor(p, s, ph, kid, ic, cx);
        if !cs.is_null() && !c.is_null() && c != kid {
            crate::host::res_val_to_status(eval_cs_append(&raw mut (*cs).ops, c, cx), err)?;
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
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    // SAFETY: caller guarantees `p`, `n`, `cs`, `ic`, `cx`, and `err` are valid.
    unsafe {
        status_ok(pg_check_stack(err))?;
        let Some(nv) = EvalNodeView::from_raw(n) else {
            return Ok(ptr::null_mut());
        };
        if nv.kind() == EN_NOTHING {
            return Ok(ptr::null_mut());
        }
        if nv.kind() == EN_ALL {
            return all_cursor_rs(p, s, cs, cx, err);
        }
        if nv.kind() == EN_NOT {
            let c = seg_cursor_rs(p, s, nv.children[0], cs, ic, cx, err)?;
            let all = all_cursor_rs(p, s, cs, cx, err)?;
            if c.is_null() {
                return Ok(all);
            }
            let mut out = ptr::null_mut();
            let st = eval_andnot_cursor(cs, cx, all, c, &raw mut out, err);
            return if st == SiftStatus::Ok {
                Ok(out)
            } else {
                Err(st)
            };
        }
        if nv.kind() == EN_LEAF {
            let lc = leaf_cursor_rs(p, s, nv.leaf(), cs, ic, cx, err)?;
            if nv.phrase() < 0 {
                return Ok(lc);
            }
            return make_phrase_cursor_rs(p, s as i32, nv.phrase(), lc, cs, ic, cx, err);
        }
        let nch = nv.children.len();
        let pos = crate::host::host_alloc_typed::<*mut c_void>(cx, nch + 1, false, false, err)?;
        let neg = crate::host::host_alloc_typed::<*mut c_void>(cx, nch.max(1), false, false, err)?;
        let (mut npos, mut nneg, mut dead, mut required) = (0usize, 0usize, false, false);
        for &k in nv.children {
            let isnot = (*k).kind == EN_NOT && nv.kind() == EN_AND;
            required |= nv.kind() == EN_AND && !isnot;
            let c = seg_cursor_rs(p, s, if isnot { *(*k).child } else { k }, cs, ic, cx, err)?;
            if c.is_null() && nv.kind() == EN_AND && !isnot {
                if cs.is_null() {
                    return Ok(ptr::null_mut());
                }
                dead = true;
            }
            if !c.is_null() {
                if isnot {
                    *neg.add(nneg) = c;
                    nneg += 1;
                } else {
                    *pos.add(npos) = c;
                    npos += 1;
                }
            }
        }
        if nv.kind() == EN_AND && !required && !dead {
            *pos.add(npos) = all_cursor_rs(p, s, cs, cx, err)?;
            npos += 1;
        }
        if npos == 0 || dead {
            return Ok(ptr::null_mut());
        }
        let mut c = ptr::null_mut();
        status_ok(eval_op_cursor(
            cs,
            cx,
            nv.kind(),
            pos,
            npos as i32,
            &raw mut c,
            err,
        ))?;
        if nv.phrase() >= 0 {
            c = make_phrase_cursor_rs(p, s as i32, nv.phrase(), c, cs, ic, cx, err)?;
        }
        if nneg > 0 {
            let mut neg_or = ptr::null_mut();
            status_ok(eval_op_cursor(
                cs,
                cx,
                EN_OR,
                neg,
                nneg as i32,
                &raw mut neg_or,
                err,
            ))?;
            let mut out = ptr::null_mut();
            status_ok(eval_andnot_cursor(cs, cx, c, neg_or, &raw mut out, err))?;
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
        let plan = &mut *p;
        let root = sift_pg_base::try_status!(
            value,
            seg_cursor_rs(plan, s as usize, plan.root, cs, ic, cx, err)
        );
        if root.is_null() || plan.score_root.is_null() {
            *out = root;
            return SiftStatus::Ok;
        }
        let mut guard = CSegCurs {
            posting: (*cs).posting,
            ops: (*cs).ops,
            leafpc: ptr::null_mut(),
            leafor: ptr::null_mut(),
        };
        let mut kids_raw = ptr::null_mut();
        let st = pg_alloc(
            cx,
            2 * size_of::<*mut c_void>(),
            false,
            false,
            &raw mut kids_raw,
            err,
        );
        crate::try_status!(st);
        let kids = kids_raw.cast::<*mut c_void>();
        *kids = root;
        let sc = match seg_cursor_rs(
            plan,
            s as usize,
            plan.score_root,
            &raw mut guard,
            ptr::null(),
            cx,
            err,
        ) {
            Ok(c) => c,
            Err(st) => return st,
        };
        *kids.add(1) = sc;
        (*cs).ops = guard.ops;
        (*cs).posting = guard.posting;
        if sc.is_null() {
            *out = ptr::null_mut();
            return SiftStatus::Ok;
        }
        eval_op_cursor(cs, cx, EN_AND, kids, 2, out, err)
    }
}
