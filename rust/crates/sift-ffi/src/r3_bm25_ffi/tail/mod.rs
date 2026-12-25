//! Portable Rust replacement for `src/bm25/tail.c` (deleted).
//!
//! Handles wide leaves (more terms than `sift.max_expansions`): naming/cache keys,
//! conjunctive superblock span narrowing, deferred top-term selection, blended DF
//! dictionary merging, and adaptive theta-driven widening.

use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::eval_abi::{CSiftPlan, CTopTerms, r3_eval_wide_memo_hint};
use super::host::check_interrupts;

mod blended_df;
mod widen;

pub(crate) use blended_df::{
    tail_top_install_rs, tail_wbuf_terms_rs, tail_weigh_top_rs, tail_wide_blended_df_rs,
};
use widen::{seg_settled, seg_ub_sums, widen_seg};
pub(crate) use widen::{
    tail_conj_sb_span_rs, tail_defer_leaf_rs, tail_wide_key_rs, tail_widen_leaf_rs,
};

/* ---- Direct infallible C-ABI exports ---- */

/// Exported directly as `sift_plan_tail_doomed`.
///
/// # Safety
/// `p` must be valid.
pub unsafe extern "C" fn sift_plan_tail_doomed(p: *const CSiftPlan) -> bool {
    // SAFETY: `p` and `p.leaves[0]` are valid when `nleaves == 1`.
    unsafe {
        let plan = &*p;
        if plan.nleaves != 1 {
            return false;
        }
        let l = &*plan.leaves;
        if !l.deferred {
            return false;
        }
        for s in 0..(plan.nsegs as usize) {
            let mut kept = 0u8;
            let nt = *l.nterms.add(s) as usize;
            let ts = *l.terms.add(s);
            for i in 0..nt {
                kept = kept.max((*ts.add(i)).info.max_bound);
            }
            let tmb = *l.tail_mb.add(s);
            if tmb > 0 && tmb >= kept {
                return true;
            }
        }
        false
    }
}

/// Exported directly as `sift_plan_remember_theta`.
///
/// # Safety
/// `p` must be valid.
pub unsafe fn sift_plan_remember_theta(p: *const CSiftPlan, k: i64, theta: f32) {
    if theta > f32::NEG_INFINITY {
        // SAFETY: `p` and `p.leaves` are valid.
        unsafe {
            let plan = &*p;
            for i in 0..(plan.nleaves as usize) {
                let l = plan.leaves.add(i);
                if (*l).deferred {
                    r3_eval_wide_memo_hint(p, l, k, theta);
                }
            }
        }
    }
}

/* ---- Fallible C-ABI entrypoints ---- */

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_plan_tail_settled(
    p: *const CSiftPlan,
    theta: f32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        let plan = &*p;
        if plan.ndeferred == 0 {
            *out = true;
            return SiftStatus::Ok;
        }
        let sum = match seg_ub_sums(plan, err) {
            Ok(s) => s,
            Err(st) => return st,
        };
        let mut settled = true;
        'outer: for i in 0..(plan.nleaves as usize) {
            if !(*plan.leaves.add(i)).deferred {
                continue;
            }
            for s in 0..(plan.nsegs as usize) {
                match seg_settled(plan, i, s, theta, &sum, err) {
                    Ok(true) => {}
                    Ok(false) => {
                        settled = false;
                        break 'outer;
                    }
                    Err(st) => return st,
                }
            }
        }
        *out = settled;
    }
    SiftStatus::Ok
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe fn sift_rs_r3_plan_widen(
    p: *mut CSiftPlan,
    theta: f32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        let plan = &mut *p;
        if plan.ndeferred == 0 {
            return SiftStatus::Ok;
        }
        let sum = match seg_ub_sums(plan, err) {
            Ok(s) => s,
            Err(st) => return st,
        };
        for i in 0..(plan.nleaves as usize) {
            if !(*plan.leaves.add(i)).deferred {
                continue;
            }
            for s in 0..(plan.nsegs as usize) {
                if let Err(st) = check_interrupts(err) {
                    return st;
                }
                match seg_settled(plan, i, s, theta, &sum, err) {
                    Ok(true) => {}
                    Ok(false) => {
                        if let Err(st) = widen_seg(plan, i, s, theta, true, &sum, err) {
                            return st;
                        }
                    }
                    Err(st) => return st,
                }
            }
        }
    }
    SiftStatus::Ok
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_plan_warm_begin(
    p: *mut CSiftPlan,
    k: i64,
    out_widened: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        let plan = &mut *p;
        let mut sum: Option<Vec<f64>> = None;
        let mut widened = false;
        for i in 0..(plan.nleaves as usize) {
            let l_ptr = plan.leaves.add(i);
            if !(*l_ptr).warm {
                continue;
            }
            if k <= 0 || k > (*l_ptr).warm_k {
                for j in 0..(plan.nleaves as usize) {
                    let lj = &mut *plan.leaves.add(j);
                    if lj.warm {
                        let mut tt = CTopTerms {
                            e: 0,
                            n: 0,
                            t: ptr::null_mut(),
                        };
                        if let Err(st) = tail_weigh_top_rs(plan, lj, &mut tt, None, err) {
                            return st;
                        }
                        if let Err(st) = tail_top_install_rs(plan, lj, &mut tt, lj.wide_w, err) {
                            return st;
                        }
                        lj.warm = false;
                    }
                }
            } else {
                (*l_ptr).warm = false;
                let warm_theta = (*l_ptr).warm_theta;
                if sum.is_none() {
                    match seg_ub_sums(plan, err) {
                        Ok(s) => sum = Some(s),
                        Err(st) => return st,
                    }
                }
                let sref = sum.as_deref().unwrap_or(&[]);
                for s in 0..(plan.nsegs as usize) {
                    if let Err(st) = widen_seg(plan, i, s, warm_theta, false, sref, err) {
                        return st;
                    }
                }
                widened = true;
            }
        }
        *out_widened = widened;
    }
    SiftStatus::Ok
}
