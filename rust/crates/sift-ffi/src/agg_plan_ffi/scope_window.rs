//! Rust helper for scope time-window whole-unit verification, backed by
//! `sift_scope_plan::window_core` and `scope_periods_cover`.

use core::ffi::c_int;
use core::ptr;

use sift_scope_plan::window_core::{WindowBoundItem, windows_whole_units};

use crate::agg_plan_ffi::scope_abi::CScopePlan;
use crate::agg_plan_ffi::scope_periods_cover::{expr_grain, window_extract_bound};
use crate::agg_plan_ffi::scope_pg_leaf::{list_nth, p2u, u2p};
use crate::ffi_guard;
use crate::guard::opt_slice;

/// Window bound metadata extracted from a PG `Const` expression.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftRsWindowBound {
    pub val: i64,
    pub btype: u32,
    pub strat: c_int,
    pub is_const: bool,
    pub is_null: bool,
}

/// Checks whether all compiled window bounds align on whole grain boundaries.
///
/// # Safety
/// `p` must be a valid readable `CScopePlan`.
pub(crate) unsafe fn sift_agg_scope_windows_whole_units(p: *const CScopePlan) -> bool {
    let mut ok = false;
    let _ = ffi_guard!(ptr::null_mut(), {
        // SAFETY: caller passes valid `CScopePlan`.
        let Some(plan) = (unsafe { p.as_ref() }) else {
            return Ok(());
        };
        if !plan.spec.ranged {
            ok = true;
            return Ok(());
        }
        let grain = if plan.spec.by_month {
            expr_grain(plan.month_expr)? as u8
        } else {
            0
        };
        let np = plan.spec.nperiods.max(1) as usize;
        let nlo = plan.spec.nlo.max(0) as usize;
        let nhi = plan.spec.nhi.max(0) as usize;
        // SAFETY: `bound_strat` holds `nlo + nhi` readable ints.
        let strats = unsafe { opt_slice(plan.spec.bound_strat, nlo + nhi) };
        let mut lo_vec = Vec::with_capacity(np * nlo);
        let mut hi_vec = Vec::with_capacity(np * nhi);
        for pi in 0..np {
            for (i, &st) in strats.iter().enumerate().take(nlo) {
                let e = list_nth(p2u(plan.lo_exprs), (pi * nlo + i) as c_int)?;
                let b = window_extract_bound(u2p(e), st)?;
                lo_vec.push(WindowBoundItem {
                    is_const: b.is_const,
                    is_null: b.is_null,
                    btype: b.btype,
                    val: b.val,
                    strat: b.strat,
                });
            }
            for i in 0..nhi {
                let e = list_nth(p2u(plan.hi_exprs), (pi * nhi + i) as c_int)?;
                let b = window_extract_bound(u2p(e), strats[nlo + i])?;
                hi_vec.push(WindowBoundItem {
                    is_const: b.is_const,
                    is_null: b.is_null,
                    btype: b.btype,
                    val: b.val,
                    strat: b.strat,
                });
            }
        }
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
    });
    ok
}
