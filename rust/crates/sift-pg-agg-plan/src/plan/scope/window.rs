use crate::guard::opt_slice;
use crate::plan::abi::scope::CScopePlan;
use crate::plan::consts::OID_DATE;
use crate::plan::host::client::{node_tags, read};
use crate::plan::scope::periods::window::expr_grain;
use sift_abi::PgNode;
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_scope_plan::window::{WindowBoundItem, windows_partial_month_count, windows_whole_units};

struct WindowBounds {
    periods: usize,
    nlo: usize,
    nhi: usize,
    lo: Vec<WindowBoundItem>,
    hi: Vec<WindowBoundItem>,
}

pub(super) unsafe fn window_bound(node: *const PgNode, strat: i32) -> WindowBoundItem {
    if node_tags(node, false).1 != 7 {
        return WindowBoundItem {
            strat,
            ..Default::default()
        };
    }
    let is_null = read::const_isnull(node) != 0;
    let btype = read::const_type(node) as u32;
    let datum = read::const_value(node);
    let val = if is_null {
        0
    } else if btype == OID_DATE {
        i64::from(datum as i32)
    } else {
        datum as i64
    };
    WindowBoundItem {
        strat,
        is_const: true,
        is_null,
        btype,
        val,
    }
}

unsafe fn collect_window_bounds(plan: &CScopePlan) -> WindowBounds {
    let periods = plan.spec.nperiods.max(1) as usize;
    let nlo = plan.spec.nlo.max(0) as usize;
    let nhi = plan.spec.nhi.max(0) as usize;
    let (strats, mut lo, mut hi) = unsafe {
        (
            opt_slice(plan.spec.bound_strat, nlo + nhi),
            list_iter_ptr::<PgNode>(plan.lo_exprs.cast()),
            list_iter_ptr::<PgNode>(plan.hi_exprs.cast()),
        )
    };
    let (lower, upper) = strats.split_at(nlo);
    let mut bounds = WindowBounds {
        periods,
        nlo,
        nhi,
        lo: Vec::with_capacity(periods * nlo),
        hi: Vec::with_capacity(periods * nhi),
    };
    for _ in 0..periods {
        for (strategies, nodes, items) in [
            (lower, &mut lo, &mut bounds.lo),
            (upper, &mut hi, &mut bounds.hi),
        ] {
            for (&strategy, node) in strategies.iter().zip(nodes) {
                items.push(unsafe { window_bound(node, strategy) });
            }
        }
    }
    bounds
}

pub(crate) unsafe fn sift_agg_scope_partial_month_periods(plan: &CScopePlan) -> i32 {
    if !plan.spec.ranged {
        return 0;
    }
    let bounds = unsafe { collect_window_bounds(plan) };
    windows_partial_month_count(
        true,
        bounds.periods,
        bounds.nlo,
        bounds.nhi,
        plan.spec.time_type,
        &bounds.lo,
        &bounds.hi,
    ) as i32
}

pub unsafe fn sift_agg_scope_windows_whole_units(plan: &CScopePlan) -> bool {
    if !plan.spec.ranged {
        return true;
    }
    let grain = if plan.spec.by_month {
        let Ok(grain) = (unsafe { expr_grain(plan.month_expr.cast()) }) else {
            return false;
        };
        grain as u8
    } else {
        0
    };
    let bounds = unsafe { collect_window_bounds(plan) };
    windows_whole_units(
        true,
        grain,
        bounds.periods,
        bounds.nlo,
        bounds.nhi,
        plan.spec.time_type,
        &bounds.lo,
        &bounds.hi,
    )
}
