use crate::guard::opt_slice;
use crate::plan::abi::scope::CScopePlan;
use crate::plan::scope::periods::window::{expr_grain, window_extract_bound};
use crate::plan::scope::pg_leaf::list_nth;
use core::ffi::c_int;
use sift_scope_plan::window::{WindowBoundItem, WindowsWholeUnitsArgs, windows_whole_units};
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftRsWindowBound {
    pub val: i64,
    pub btype: u32,
    pub strat: c_int,
    pub is_const: bool,
    pub is_null: bool,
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
            let np = plan.spec.nperiods.max(1) as usize;
            let nlo = plan.spec.nlo.max(0) as usize;
            let nhi = plan.spec.nhi.max(0) as usize;
            let strats = opt_slice(plan.spec.bound_strat, nlo + nhi);
            let mut lo_vec = Vec::with_capacity(np * nlo);
            let mut hi_vec = Vec::with_capacity(np * nhi);
            for pi in 0..np {
                for (i, &st) in strats.iter().enumerate().take(nlo) {
                    let e = list_nth((plan.lo_exprs) as usize as u64, (pi * nlo + i) as c_int)?
                        as usize as *mut sift_abi::PgNode;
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
                    let e = list_nth((plan.hi_exprs) as usize as u64, (pi * nhi + i) as c_int)?
                        as usize as *mut sift_abi::PgNode;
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
            ok = windows_whole_units(WindowsWholeUnitsArgs {
                ranged: plan.spec.ranged,
                grain,
                nperiods: np,
                nlo,
                nhi,
                time_type: plan.spec.time_type,
                lo_bounds: &lo_vec,
                hi_bounds: &hi_vec,
            });
            Ok(())
        })();
        ok
    }
}
