use crate::guard::opt_slice;
use crate::plan::abi::scope::CScopePlan;
use crate::plan::scope::periods::window::{expr_grain, window_extract_bound};
use crate::plan::scope::pg_leaf::list_nth;
use core::ffi::c_int;
use sift_scope_plan::window::{WindowBoundItem, windows_partial_month_count, windows_whole_units};
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftRsWindowBound {
    pub val: i64,
    pub btype: u32,
    pub strat: c_int,
    pub is_const: bool,
    pub is_null: bool,
}
unsafe fn collect_window_bounds(
    plan: &CScopePlan,
) -> Result<
    (
        usize,
        usize,
        usize,
        Vec<WindowBoundItem>,
        Vec<WindowBoundItem>,
    ),
    sift_host::SiftError,
> {
    let np = plan.spec.nperiods.max(1) as usize;
    let nlo = plan.spec.nlo.max(0) as usize;
    let nhi = plan.spec.nhi.max(0) as usize;
    let strats = unsafe { opt_slice(plan.spec.bound_strat, nlo + nhi) };
    let mut lo_vec = Vec::with_capacity(np * nlo);
    let mut hi_vec = Vec::with_capacity(np * nhi);
    for pi in 0..np {
        for (i, &st) in strats.iter().enumerate().take(nlo) {
            let e = list_nth((plan.lo_exprs) as usize as u64, (pi * nlo + i) as i32)? as usize
                as *mut sift_abi::PgNode;
            let b = window_extract_bound(e, st)?;
            lo_vec.push(WindowBoundItem {
                is_const: b.is_const,
                is_null: b.is_null,
                btype: b.btype,
                val: b.val,
                strat: b.strat,
            });
        }
        for i in 0..nhi {
            let e = list_nth((plan.hi_exprs) as usize as u64, (pi * nhi + i) as i32)? as usize
                as *mut sift_abi::PgNode;
            let b = window_extract_bound(e, strats[nlo + i])?;
            hi_vec.push(WindowBoundItem {
                is_const: b.is_const,
                is_null: b.is_null,
                btype: b.btype,
                val: b.val,
                strat: b.strat,
            });
        }
    }
    Ok((np, nlo, nhi, lo_vec, hi_vec))
}
pub(crate) unsafe fn sift_agg_scope_partial_month_periods(p: *const CScopePlan) -> i32 {
    unsafe {
        let mut partial = 0i32;
        let _: Result<(), sift_host::SiftError> = (|| {
            let Some(plan) = p.as_ref() else {
                return Ok(());
            };
            if !plan.spec.ranged {
                return Ok(());
            }
            let (np, nlo, nhi, lo_vec, hi_vec) = collect_window_bounds(plan)?;
            partial = windows_partial_month_count(
                plan.spec.ranged,
                np,
                nlo,
                nhi,
                plan.spec.time_type,
                &lo_vec,
                &hi_vec,
            ) as i32;
            Ok(())
        })();
        partial
    }
}
pub unsafe fn sift_agg_scope_windows_whole_units(p: *const CScopePlan) -> bool {
    unsafe {
        let mut ok = false;
        let _: Result<(), sift_host::SiftError> = (|| {
            let Some(plan) = p.as_ref() else {
                return Ok(());
            };
            if !plan.spec.ranged {
                ok = true;
                return Ok(());
            }
            let grain = if plan.spec.by_month {
                expr_grain(plan.month_expr.cast())? as u8
            } else {
                0
            };
            let (np, nlo, nhi, lo_vec, hi_vec) = collect_window_bounds(plan)?;
            ok = windows_whole_units(
                plan.spec.ranged,
                grain,
                np,
                nlo,
                nhi,
                plan.spec.time_type,
                &lo_vec,
                &hi_vec,
            );
            Ok(())
        })();
        ok
    }
}
