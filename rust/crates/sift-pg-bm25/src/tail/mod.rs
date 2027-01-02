use super::eval_abi::{CSiftPlan, CTopTerms};
use super::host::check_interrupts_err;
use core::ptr;

use sift_host::SiftError;
mod blended_df;
mod widen;
pub(crate) use blended_df::{tail_top_install_rs, tail_wbuf_terms_rs, tail_weigh_top_rs, tail_wide_blended_df_rs};
use widen::{seg_settled, seg_ub_sums, widen_seg};
pub(crate) use widen::{tail_conj_sb_span_rs, tail_defer_leaf_rs, tail_wide_key_rs, tail_widen_leaf_rs};

pub fn sift_plan_tail_doomed(plan: &CSiftPlan) -> bool {
    let pv = crate::views::Bm25PlanView::from_ref(plan);
    if pv.leaves.len() != 1 || !pv.leaves[0].deferred {
        return false;
    }
    let nsegs = plan.segments.len();
    let lv = crate::views::EvalLeafView::from_ref(&pv.leaves[0], nsegs);
    let tail_mb = unsafe { sift_pg_base::guard::opt_slice(lv.raw.tail_mb, nsegs) };
    for s in 0..nsegs {
        let kept = lv.seg_terms(s).iter().map(|t| t.info.max_bound).max().unwrap_or(0);
        let tmb = tail_mb.get(s).copied().unwrap_or(0);
        if tmb > 0 && tmb >= kept {
            return true;
        }
    }
    false
}
pub fn sift_plan_remember_theta(plan: &mut CSiftPlan, k: i64, theta: f32) {
    if theta > f32::NEG_INFINITY {
        let nleaves = plan.nleaves.max(0) as usize;
        for i in 0..nleaves {
            let l = plan.leaves_mut()[i];
            if l.deferred {
                crate::wmemo_prefix_api::sift_wide_memo_hint(plan, &l, k, theta);
            }
        }
    }
}
macro_rules! for_each_deferred_seg {
    ($plan:expr, |$i:ident, $s:ident, $sum:ident| $body:block) => {
        if $plan.ndeferred != 0 {
            let $sum = seg_ub_sums($plan)?;
            for $i in 0..($plan.nleaves.max(0) as usize) {
                if !$plan.leaves_mut()[$i].deferred {
                    continue;
                }
                for $s in 0..$plan.segments.len() {
                    $body
                }
            }
        }
    };
}
pub(crate) fn tail_settled(plan: &mut CSiftPlan, theta: f32) -> Result<bool, SiftError> {
    for_each_deferred_seg!(plan, |i, s, sum| {
        if !seg_settled(plan, i, s, theta, &sum) {
            return Ok(false);
        }
    });
    Ok(true)
}
pub(crate) fn widen(plan: &mut CSiftPlan, theta: f32) -> Result<(), SiftError> {
    for_each_deferred_seg!(plan, |i, s, sum| {
        check_interrupts_err()?;
        if !seg_settled(plan, i, s, theta, &sum) {
            widen_seg(plan, i, s, theta, true, &sum)?;
        }
    });
    Ok(())
}
crate::pg_safe_fns! {
pub(crate) fn warm_begin(plan: &mut CSiftPlan, k: i64) -> Result<bool, SiftError> {
        let mut sum: Option<Vec<f64>> = None;
        let mut widened = false;
        let nleaves = plan.nleaves.max(0) as usize;
        for i in 0..nleaves {
            if !plan.leaves()[i].warm {
                continue;
            }
            if k <= 0 || k > plan.leaves()[i].warm_k {
                for j in 0..nleaves {
                    if plan.leaves()[j].warm {
                        let lj = &mut *(&raw mut plan.leaves_mut()[j]);
                        let mut tt = CTopTerms { e: 0, n: 0, t: ptr::null_mut() };
                        tail_weigh_top_rs(plan, lj, &mut tt, None)?;
                        tail_top_install_rs(plan, lj, &mut tt, lj.wide_w)?;
                        lj.warm = false;
                    }
                }
            } else {
                let l = &mut plan.leaves_mut()[i];
                l.warm = false;
                let warm_theta = l.warm_theta;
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
