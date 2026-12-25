//! Per-segment codec cursor tree builders (`seg_cursor`, `seg_rank_cursor`).

use crate::r3_bm25_ffi::status::status_ok;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::r3_bm25_ffi::eval_abi::{
    CEvalLeaf, CEvalNode, CIterCurs, CSegCurs, CSiftPlan, EN_ALL, EN_AND, EN_LEAF, EN_NOT,
    EN_NOTHING, EN_OR, r3_eval_andnot_cursor, r3_eval_cs_append, r3_eval_op_cursor,
    r3_eval_phrase_cursor, r3_eval_post_open_blob_or_seg,
};
use crate::r3_bm25_ffi::host::{r3_host_alloc, r3_host_check_stack};
use crate::r3_bm25_ffi::liveness::sift_rs_r3_seg_live_cursor;
use crate::r3_bm25_ffi::seg_abi::r3_seg_post_cursor;

unsafe fn leaf_cursor_rs(
    p: &mut CSiftPlan,
    s: usize,
    leaf_idx: usize,
    cs: *mut CSegCurs,
    ic: *const CIterCurs,
    cx: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    // SAFETY: `p.leaves`, `p.seg`, `cs`, `ic`, and `cx` are valid.
    unsafe {
        let l: &CEvalLeaf = &*p.leaves.add(leaf_idx);
        let nt = (*l.nterms.add(s)).max(0) as usize;
        let alloc_n = nt.max(1);
        let kid = crate::r3_bm25_ffi::host::host_alloc_typed::<*mut c_void>(
            cx, alloc_n, false, false, err,
        )?;
        let pc = crate::r3_bm25_ffi::host::host_alloc_typed::<*mut c_void>(
            cx, alloc_n, false, false, err,
        )?;
        let narrowed = !cs.is_null() && !(*cs).leafor.is_null() && l.scoring && nt > 1;
        let terms = *l.terms.add(s);
        let seg = *p.seg.add(s);
        for i in 0..nt {
            let t = &*terms.add(i);
            let mut pci: *mut c_void = ptr::null_mut();
            status_ok(r3_eval_post_open_blob_or_seg(
                seg,
                &raw const t.info,
                t.blob,
                cx,
                &raw mut pci,
                err,
            ))?;
            *pc.add(i) = pci;
            *kid.add(i) = r3_seg_post_cursor(pci);
            if !cs.is_null() && !narrowed {
                status_ok(r3_eval_cs_append(&raw mut (*cs).posting, pci, cx, err))?;
            }
        }
        let mut orc: *mut c_void = ptr::null_mut();
        if nt > 0 {
            status_ok(r3_eval_op_cursor(
                cs,
                cx,
                EN_OR,
                kid,
                nt as c_int,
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
    cx: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    // SAFETY: `p.seg[s]` is valid.
    unsafe {
        let mut c: *mut c_void = ptr::null_mut();
        status_ok(sift_rs_r3_seg_live_cursor(
            *p.seg.add(s),
            cx,
            &raw mut c,
            err,
        ))?;
        if !cs.is_null() {
            status_ok(r3_eval_cs_append(&raw mut (*cs).ops, c, cx, err))?;
        }
        Ok(c)
    }
}

unsafe fn make_phrase_cursor_rs(
    p: &mut CSiftPlan,
    s: c_int,
    ph: c_int,
    kid: *mut c_void,
    cs: *mut CSegCurs,
    ic: *const CIterCurs,
    cx: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    // SAFETY: calls `r3_eval_phrase_cursor`.
    unsafe {
        let mut c: *mut c_void = ptr::null_mut();
        status_ok(r3_eval_phrase_cursor(
            p, s, ph, kid, ic, cx, &raw mut c, err,
        ))?;
        if !cs.is_null() && !c.is_null() && c != kid {
            status_ok(r3_eval_cs_append(&raw mut (*cs).ops, c, cx, err))?;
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
    cx: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    // SAFETY: `n` is a valid `EvalNode` tree.
    unsafe {
        status_ok(r3_host_check_stack(err))?;
        let node = &*n;
        if node.kind == EN_NOTHING {
            return Ok(ptr::null_mut());
        }
        if node.kind == EN_ALL {
            return all_cursor_rs(p, s, cs, cx, err);
        }
        if node.kind == EN_NOT {
            let c = seg_cursor_rs(p, s, *node.child, cs, ic, cx, err)?;
            let all = all_cursor_rs(p, s, cs, cx, err)?;
            if c.is_null() {
                return Ok(all);
            }
            let mut out: *mut c_void = ptr::null_mut();
            let st = r3_eval_andnot_cursor(cs, cx, all, c, &raw mut out, err);
            return if st == SiftStatus::Ok {
                Ok(out)
            } else {
                Err(st)
            };
        }
        if node.kind == EN_LEAF {
            let lc = leaf_cursor_rs(p, s, node.leaf as usize, cs, ic, cx, err)?;
            if node.phrase < 0 {
                return Ok(lc);
            }
            return make_phrase_cursor_rs(p, s as c_int, node.phrase, lc, cs, ic, cx, err);
        }
        let nch = node.nchild.max(0) as usize;
        let pos = crate::r3_bm25_ffi::host::host_alloc_typed::<*mut c_void>(
            cx,
            nch + 1,
            false,
            false,
            err,
        )?;
        let neg = crate::r3_bm25_ffi::host::host_alloc_typed::<*mut c_void>(
            cx,
            nch.max(1),
            false,
            false,
            err,
        )?;
        let mut npos = 0usize;
        let mut nneg = 0usize;
        let mut dead = false;
        let mut required = false;
        for i in 0..nch {
            let k = *node.child.add(i);
            let isnot = (*k).kind == EN_NOT && node.kind == EN_AND;
            required |= node.kind == EN_AND && !isnot;
            let c = seg_cursor_rs(p, s, if isnot { *(*k).child } else { k }, cs, ic, cx, err)?;
            if c.is_null() && node.kind == EN_AND && !isnot {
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
        if node.kind == EN_AND && !required && !dead {
            *pos.add(npos) = all_cursor_rs(p, s, cs, cx, err)?;
            npos += 1;
        }
        if npos == 0 || dead {
            return Ok(ptr::null_mut());
        }
        let mut c: *mut c_void = ptr::null_mut();
        status_ok(r3_eval_op_cursor(
            cs,
            cx,
            node.kind,
            pos,
            npos as c_int,
            &raw mut c,
            err,
        ))?;
        if node.phrase >= 0 {
            c = make_phrase_cursor_rs(p, s as c_int, node.phrase, c, cs, ic, cx, err)?;
        }
        if nneg > 0 {
            let mut neg_or: *mut c_void = ptr::null_mut();
            status_ok(r3_eval_op_cursor(
                cs,
                cx,
                EN_OR,
                neg,
                nneg as c_int,
                &raw mut neg_or,
                err,
            ))?;
            let mut out: *mut c_void = ptr::null_mut();
            status_ok(r3_eval_andnot_cursor(cs, cx, c, neg_or, &raw mut out, err))?;
            c = out;
        }
        Ok(c)
    }
}

// Exported directly as `iter_filter_sb`.

/* ---- C-ABI entrypoints ---- */

/// # Safety
/// Caller provides valid pointers.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_r3_eval_seg_cursor(
    p: *mut CSiftPlan,
    s: c_int,
    n: *const CEvalNode,
    cs: *mut CSegCurs,
    ic: *const CIterCurs,
    cx: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarded to `seg_cursor_rs`.
    unsafe {
        match seg_cursor_rs(&mut *p, s as usize, n, cs, ic, cx, err) {
            Ok(c) => {
                *out = c;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe fn sift_rs_r3_seg_rank_cursor(
    p: *mut CSiftPlan,
    s: c_int,
    cs: *mut CSegCurs,
    ic: *const CIterCurs,
    cx: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        let plan = &mut *p;
        let root = match seg_cursor_rs(plan, s as usize, plan.root, cs, ic, cx, err) {
            Ok(c) => c,
            Err(st) => return st,
        };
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
        let mut kids_raw: *mut c_void = ptr::null_mut();
        let st = r3_host_alloc(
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
        r3_eval_op_cursor(cs, cx, EN_AND, kids, 2, out, err)
    }
}
