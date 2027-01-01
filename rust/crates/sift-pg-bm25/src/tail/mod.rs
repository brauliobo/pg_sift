use super::eval_abi::{CSiftPlan, CTopTerms};
use super::host::check_interrupts_err;
use core::ptr;

use sift_host::SiftError;
mod blended_df;
mod widen;
pub(crate) use blended_df::{tail_top_install_rs, tail_wbuf_terms_rs, tail_weigh_top_rs, tail_wide_blended_df_rs};
use widen::{seg_settled, seg_ub_sums, widen_seg};
pub(crate) use widen::{tail_conj_sb_span_rs, tail_defer_leaf_rs, tail_wide_key_rs, tail_widen_leaf_rs};

pub unsafe fn sift_plan_tail_doomed(plan: &CSiftPlan) -> bool {
    unsafe {
        if plan.nleaves != 1 {
            return false;
        }
        let l = &*plan.leaves;
        if !l.deferred {
            return false;
        }
        for s in 0..plan.segments.len() {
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
pub unsafe fn sift_plan_remember_theta(plan: &mut CSiftPlan, k: i64, theta: f32) {
    if theta > f32::NEG_INFINITY {
        unsafe {
            for i in 0..(plan.nleaves as usize) {
                let l = plan.leaves.add(i);
                if (*l).deferred {
                    crate::wmemo_prefix_api::sift_wide_memo_hint(plan, &*l, k, theta);
                }
            }
        }
    }
}
pub(crate) unsafe fn tail_settled(plan: &mut CSiftPlan, theta: f32) -> Result<bool, SiftError> {
    unsafe {
        if plan.ndeferred == 0 {
            return Ok(true);
        }
        let sum = seg_ub_sums(plan)?;
        for i in 0..(plan.nleaves as usize) {
            if !(*plan.leaves.add(i)).deferred {
                continue;
            }
            for s in 0..plan.segments.len() {
                if !seg_settled(plan, i, s, theta, &sum) {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}
pub(crate) unsafe fn widen(plan: &mut CSiftPlan, theta: f32) -> Result<(), SiftError> {
    unsafe {
        if plan.ndeferred == 0 {
            return Ok(());
        }
        let sum = seg_ub_sums(plan)?;
        for i in 0..(plan.nleaves as usize) {
            if !(*plan.leaves.add(i)).deferred {
                continue;
            }
            for s in 0..plan.segments.len() {
                check_interrupts_err()?;
                if !seg_settled(plan, i, s, theta, &sum) {
                    widen_seg(plan, i, s, theta, true, &sum)?;
                }
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn warm_begin(plan: &mut CSiftPlan, k: i64) -> Result<bool, SiftError> {
    unsafe {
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
                        let mut tt = CTopTerms { e: 0, n: 0, t: ptr::null_mut() };
                        tail_weigh_top_rs(plan, lj, &mut tt, None)?;
                        tail_top_install_rs(plan, lj, &mut tt, lj.wide_w)?;
                        lj.warm = false;
                    }
                }
            } else {
                (*l_ptr).warm = false;
                let warm_theta = (*l_ptr).warm_theta;
                if sum.is_none() {
                    sum = Some(seg_ub_sums(plan)?);
                }
                let sref = sum.as_deref().unwrap_or(&[]);
                for s in 0..plan.segments.len() {
                    widen_seg(plan, i, s, warm_theta, false, sref)?;
                }
                widened = true;
            }
        }
        Ok(widened)
    }
}
