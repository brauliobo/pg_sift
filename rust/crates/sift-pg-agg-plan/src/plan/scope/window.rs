use crate::plan::abi::scope::ScopePlan;
use crate::plan::consts::OID_DATE;
use crate::plan::host::client::{node_tags, read};
use sift_abi::PgNode;
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_scope_plan::window::{WindowBoundItem, month_reads, windows_whole_units};

struct WindowBounds {
    periods: usize,
    nlo: usize,
    nhi: usize,
    lo: Vec<WindowBoundItem>,
    hi: Vec<WindowBoundItem>,
}

pub(super) fn window_bound(node: *const PgNode, strat: i32) -> WindowBoundItem {
    if node_tags(node, false).1 != 7 {
        return WindowBoundItem { strat, ..Default::default() };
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
    WindowBoundItem { strat, is_const: true, is_null, btype, val }
}

unsafe fn collect_window_bounds(plan: &ScopePlan<'_>) -> WindowBounds {
    let periods = plan.spec.nperiods.max(1) as usize;
    let (lower, upper) = plan.spec.bounds();
    let (nlo, nhi) = (lower.len(), upper.len());
    let (mut lo, mut hi) =
        unsafe { (list_iter_ptr::<PgNode>(plan.lo_exprs.cast()), list_iter_ptr::<PgNode>(plan.hi_exprs.cast())) };
    let mut bounds = WindowBounds {
        periods,
        nlo,
        nhi,
        lo: Vec::with_capacity(periods * nlo),
        hi: Vec::with_capacity(periods * nhi),
    };
    for _ in 0..periods {
        for (strategies, nodes, items) in [(lower, &mut lo, &mut bounds.lo), (upper, &mut hi, &mut bounds.hi)] {
            for (&strategy, node) in strategies.iter().zip(nodes) {
                items.push(window_bound(node, strategy));
            }
        }
    }
    bounds
}

pub(crate) unsafe fn scope_month_reads(plan: &ScopePlan<'_>) -> sift_scope_plan::window::MonthReads {
    if !plan.spec.ranged {
        return Default::default();
    }
    let bounds = unsafe { collect_window_bounds(plan) };
    month_reads(true, bounds.periods, bounds.nlo, bounds.nhi, plan.spec.time_type, &bounds.lo, &bounds.hi)
}

pub unsafe fn sift_agg_scope_windows_whole_units(plan: &ScopePlan<'_>) -> bool {
    if !plan.spec.ranged {
        return true;
    }
    let grain = if plan.spec.by_month { plan.spec.month_grain } else { 0 };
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
