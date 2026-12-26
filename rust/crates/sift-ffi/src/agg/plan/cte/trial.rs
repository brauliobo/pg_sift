//! Sans-IO `CteTrialDriver`, CTE policy, plan cost comparisons, adaptive
//! break-even, partition pruning, and rank-sort eligibility FFI.

use core::slice;

use sift_cost::{PlanCostSummary, plan_equiv_cost, plan_no_costlier, plan_no_costlier_plain};
use sift_plan_ir::PathCost;
use sift_planner::{CteTrialDriver, CteVariantId, DriverStep, PlannedStmtSummary, PlannerConfig};

use crate::agg::plan::abi::ir::{
    SiftRsCatalog, SiftRsCteDriver, SiftRsPathCost, SiftRsPlannerConfig, SiftRsQueryIr, drop_boxed,
};

/// C-ABI step output from `CteTrialDriver::begin` / `CteTrialDriver::feed`.
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct SiftRsCteStep {
    /// `0` = PlanVariant, `1` = Done.
    pub done: bool,
    /// `0`=Original, `1`=DimInlined, `2`=KeptDimensions, `3`=CteInlined,
    /// `4`=LateralShared, `5`=UnionBuckets.
    pub variant: u8,
    pub pin_join_origins: bool,
    pub drop_redundant_lineage_quals: bool,
    pub scope_only_inline: bool,
    pub lateral_share: bool,
    pub union_buckets: bool,
    pub runs_agg_scan: bool,
    pub variants_evaluated: u32,
    pub cost: SiftRsPathCost,
}

/// C-ABI planned statement summary fed back into `CteTrialDriver::feed`.
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct SiftRsPlannedStmtSummary {
    pub cost: SiftRsPathCost,
    pub has_equiv_plain_cost: bool,
    pub equiv_plain_cost: f64,
    pub runs_agg_scan: bool,
    pub has_scope: bool,
    pub has_parallel_append: bool,
    pub repeated_lateral_work: bool,
    pub union_scans_safe: bool,
    pub full_join_order_needed: bool,
}

/// C-ABI CTE eligibility summary.
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct SiftRsCteEligibility {
    pub has_cte: bool,
    pub scannable: bool,
    pub lateral_share_eligible: bool,
    pub union_buckets_eligible: bool,
    pub pin_join_origins: bool,
    pub n_dim_ctes: u32,
    pub n_scope_ctes: u32,
    pub n_inline_ctes: u32,
    pub n_raising_ctes: u32,
}

fn variant_to_u8(v: CteVariantId) -> u8 {
    match v {
        CteVariantId::Original => 0,
        CteVariantId::DimInlined => 1,
        CteVariantId::KeptDimensions => 2,
        CteVariantId::CteInlined => 3,
        CteVariantId::LateralShared => 4,
        CteVariantId::UnionBuckets => 5,
    }
}

fn step_to_ffi(step: DriverStep) -> SiftRsCteStep {
    match step {
        DriverStep::PlanVariant(op) => SiftRsCteStep {
            done: false,
            variant: variant_to_u8(op.variant),
            pin_join_origins: op.pin_join_origins,
            drop_redundant_lineage_quals: op.drop_redundant_lineage_quals,
            scope_only_inline: op.scope_only_inline,
            lateral_share: op.lateral_share,
            union_buckets: op.union_buckets,
            ..SiftRsCteStep::default()
        },
        DriverStep::Done(win) => SiftRsCteStep {
            done: true,
            variant: variant_to_u8(win.variant),
            runs_agg_scan: win.runs_agg_scan,
            variants_evaluated: win.variants_evaluated,
            cost: SiftRsPathCost::from(win.cost),
            ..SiftRsCteStep::default()
        },
    }
}

/// Allocates a new sans-IO [`CteTrialDriver`].
///
/// # Safety
/// `cfg` may be null (defaults apply) or a valid pointer.
pub unsafe fn sift_rs_cte_driver_new(cfg: *const SiftRsPlannerConfig) -> *mut SiftRsCteDriver {
    // SAFETY: caller provides null or valid `SiftRsPlannerConfig`.
    let pcfg = unsafe { cfg.as_ref() }
        .copied()
        .map_or_else(PlannerConfig::default, PlannerConfig::from);
    Box::into_raw(Box::new(SiftRsCteDriver {
        inner: CteTrialDriver::new(pcfg),
    }))
}

/// Drops a [`SiftRsCteDriver`] handle.
///
/// # Safety
/// `driver` must be null or returned by `sift_rs_cte_driver_new`.
pub unsafe fn sift_rs_cte_driver_drop(driver: *mut SiftRsCteDriver) {
    // SAFETY: caller returns ownership of a `sift_rs_cte_driver_new` handle.
    unsafe { drop_boxed(driver) };
}

/// Begins a CTE trial sequence on `ir` + `catalog`.
///
/// # Safety
/// `driver`, `ir`, `catalog`, and `out` must be valid pointers.
pub unsafe fn sift_rs_cte_driver_begin(
    driver: *mut SiftRsCteDriver,
    ir: *const SiftRsQueryIr,
    catalog: *const SiftRsCatalog,
    out: *mut SiftRsCteStep,
) -> bool {
    // SAFETY: caller provides valid pointers for all arguments.
    let (Some(drv), Some(ir_ref), Some(cat_ref), Some(o)) = (
        unsafe { driver.as_mut() },
        unsafe { ir.as_ref() },
        unsafe { catalog.as_ref() },
        unsafe { out.as_mut() },
    ) else {
        return false;
    };
    *o = step_to_ffi(drv.inner.begin(&ir_ref.inner, &cat_ref.inner));
    true
}

/// Feeds one planned variant summary into `driver` and returns the next step.
///
/// # Safety
/// `driver`, `summary`, and `out` must be valid pointers.
pub unsafe fn sift_rs_cte_driver_feed(
    driver: *mut SiftRsCteDriver,
    summary: *const SiftRsPlannedStmtSummary,
    out: *mut SiftRsCteStep,
) -> bool {
    // SAFETY: caller provides valid pointers for all arguments.
    let (Some(drv), Some(s), Some(o)) = (
        unsafe { driver.as_mut() },
        unsafe { summary.as_ref() },
        unsafe { out.as_mut() },
    ) else {
        return false;
    };
    let ps = PlannedStmtSummary {
        variant: None,
        cost: PathCost::from(s.cost),
        equiv_plain_cost: s.has_equiv_plain_cost.then_some(s.equiv_plain_cost),
        runs_agg_scan: s.runs_agg_scan,
        has_scope: s.has_scope,
        has_parallel_append: s.has_parallel_append,
        repeated_lateral_work: s.repeated_lateral_work,
        union_scans_safe: s.union_scans_safe,
        full_join_order_needed: s.full_join_order_needed,
    };
    *o = step_to_ffi(drv.inner.feed(ps));
    true
}

/// `sift_cost::plan_no_costlier`: compares `(disabled_nodes, total)` with `fuzz`.
pub extern "C" fn sift_rs_plan_no_costlier(
    a_disabled: i32,
    a_total: f64,
    b_disabled: i32,
    b_total: f64,
    fuzz: f64,
) -> bool {
    let a = PathCost {
        disabled_nodes: a_disabled,
        startup: 0.0,
        total: a_total,
    };
    let b = PathCost {
        disabled_nodes: b_disabled,
        startup: 0.0,
        total: b_total,
    };
    plan_no_costlier(a, b, fuzz)
}

/// `sift_cost::plan_no_costlier_plain`: compares rewritten vs plain (with optional equivalent cost).
///
/// # Safety
/// `eff_plain_out` may be null or a valid writable `*mut f64`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_plan_no_costlier_plain(
    rew_disabled: i32,
    rew_total: f64,
    plain_disabled: i32,
    plain_total: f64,
    has_equiv: bool,
    equiv_plain: f64,
    fuzz: f64,
    eff_plain_out: *mut f64,
) -> bool {
    let rew = PathCost {
        disabled_nodes: rew_disabled,
        startup: 0.0,
        total: rew_total,
    };
    let plain = PlanCostSummary {
        cost: PathCost {
            disabled_nodes: plain_disabled,
            startup: 0.0,
            total: plain_total,
        },
        equiv_total: has_equiv.then_some(equiv_plain),
    };
    let (wins, eff) = plan_no_costlier_plain(rew, plain, fuzz);
    // SAFETY: caller passes null or a valid writable `f64` pointer.
    if let Some(slot) = unsafe { eff_plain_out.as_mut() } {
        *slot = eff;
    }
    wins
}

/// `sift_cost::plan_equiv_cost`.
pub extern "C" fn sift_rs_plan_equiv_cost(
    plain_total: f64,
    plain_own: f64,
    child_scaled: f64,
    row_scale: f64,
) -> f64 {
    plan_equiv_cost(plain_total, plain_own, child_scaled, row_scale)
}

/// Pure rank-sort rewrite eligibility decision (replaces `agg/order/rank_plan.c` predicate).
pub fn sift_rs_rank_sort_eligible(
    bound: bool,
    parallel: bool,
    plan_rows: f64,
    min_rows: f64,
    num_cols: i32,
    max_keys: i32,
    all_keys_ok: bool,
    single_int_cmp: bool,
) -> bool {
    if bound || parallel || plan_rows < min_rows || num_cols < 1 || num_cols > max_keys {
        return false;
    }
    if !all_keys_ok {
        return false;
    }
    num_cols > 1 || !single_int_cmp
}

/// Pure CTE copy cap calculation (`cte_copy_cap` in `agg/plan/cte/inline.c`).
///
/// # Safety
/// If `n_body > 0`, `body_copies` and `body_expanded` must each point to `n_body` readable `i32`s.
pub unsafe extern "C" fn sift_rs_cte_copy_cap(
    copies: i32,
    body_copies: *const i32,
    body_expanded: *const i32,
    n_body: u32,
    max_copies: i32,
    max_nested: i32,
) -> i32 {
    let cap = if copies > 1 { max_nested } else { max_copies };
    let mut limit = (cap / copies.max(1)).max(1);
    if !body_copies.is_null() && !body_expanded.is_null() && n_body > 0 {
        // SAFETY: caller guarantees `body_copies` and `body_expanded` have `n_body` elements.
        let bc = unsafe { slice::from_raw_parts(body_copies, n_body as usize) };
        // SAFETY: caller guarantees `body_expanded` has `n_body` elements.
        let be = unsafe { slice::from_raw_parts(body_expanded, n_body as usize) };
        for (&c, &exp) in bc.iter().zip(be.iter()) {
            if c > 0 {
                let bound = 1 + (max_copies - exp) / c;
                if bound < limit {
                    limit = bound;
                }
            }
        }
    }
    limit
}
