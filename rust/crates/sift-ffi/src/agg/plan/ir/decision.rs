//! Live `plan_query` / `plan_scope` invocation and `PlanDecision` accessors.

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_plan_ir::PlanDecision;
use sift_planner::{PlannerConfig, plan_query};
use sift_scope_plan::{ScopePlanChoice, plan_scope};

use crate::ffi_guard;

use crate::agg::plan::abi::ir::{
    SiftRsCatalog, SiftRsPathCost, SiftRsPlanDecision, SiftRsPlannerConfig, SiftRsQueryIr,
};

/// C-ABI summary of a [`PlanDecision`].
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct SiftRsDecisionSummary {
    pub action_count: u32,
    pub refusal_count: u32,
    pub card_estimates: u32,
    pub scope_checks: u32,
    pub cte_variants_tried: u32,
    pub paths_emitted: u32,
}

/// C-ABI flattened action view for `host_pg/plan_emit.c`.
///
/// `action_kind`:
/// - `0` = TryQueryVariant (`sub_kind` = RewriteVariantKind)
/// - `1` = AddCustomPath (`sub_kind` = CustomPathSpec discriminant 0..=11)
/// - `2` = AddOrderedAggPath
/// - `3` = SetRelRows
/// - `4` = PriceDistinctSorts
/// - `5` = AddUnionSemiProbe
/// - `6` = ApplyRankSorts
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct SiftRsPlanActionView {
    pub action_kind: u8,
    pub sub_kind: u8,
    pub bool_flag0: bool,
    pub bool_flag1: bool,
    pub rel_id: u32,
    pub index_id: u32,
    pub aux_u32: u32,
    pub workers: i32,
    pub cost: SiftRsPathCost,
    pub rows: f64,
}

/// Runs `sift_planner::plan_query(ir, catalog, cfg)` and returns an owned decision handle.
///
/// # Safety
/// `ir`, `catalog`, `cfg`, and `out` must be valid pointers; `err` may be null or valid.
pub unsafe extern "C" fn sift_rs_plan_query(
    ir: *const SiftRsQueryIr,
    catalog: *const SiftRsCatalog,
    cfg: *const SiftRsPlannerConfig,
    out: *mut *mut SiftRsPlanDecision,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers for `ir`, `catalog`, `cfg`, and `out`.
        let ir_ref = unsafe { ir.as_ref() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_rs_plan_query: ir is null".to_owned(),
        })?;
        // SAFETY: caller provides valid `catalog` pointer.
        let cat_ref = unsafe { catalog.as_ref() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_rs_plan_query: catalog is null".to_owned(),
        })?;
        // SAFETY: caller provides null or valid `cfg` pointer.
        let pcfg = unsafe { cfg.as_ref() }
            .copied()
            .map_or_else(PlannerConfig::default, PlannerConfig::from);
        // SAFETY: caller provides valid writable `out` pointer.
        let out_slot = unsafe { out.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_rs_plan_query: out is null".to_owned(),
        })?;
        let decision = plan_query(&ir_ref.inner, &cat_ref.inner, &pcfg);
        *out_slot = Box::into_raw(Box::new(SiftRsPlanDecision { inner: decision }));
        Ok(())
    })
}

/// Runs `sift_scope_plan::plan_scope(ir, catalog)` and wraps the result as a `SiftRsPlanDecision`.
///
/// # Safety
/// `ir`, `catalog`, and `out` must be valid pointers; `err` may be null or valid.
pub unsafe extern "C" fn sift_rs_plan_scope(
    ir: *const SiftRsQueryIr,
    catalog: *const SiftRsCatalog,
    out: *mut *mut SiftRsPlanDecision,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid `ir` pointer.
        let ir_ref = unsafe { ir.as_ref() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_rs_plan_scope: ir is null".to_owned(),
        })?;
        // SAFETY: caller provides valid `catalog` pointer.
        let cat_ref = unsafe { catalog.as_ref() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_rs_plan_scope: catalog is null".to_owned(),
        })?;
        // SAFETY: caller provides valid writable `out` pointer.
        let out_slot = unsafe { out.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_rs_plan_scope: out is null".to_owned(),
        })?;
        let mut decision = PlanDecision::empty();
        decision.diagnostics.scope_checks = 1;
        match plan_scope(&ir_ref.inner, &cat_ref.inner) {
            ScopePlanChoice::Fallback(r) => decision.refusals.push(r),
            choice => match choice.into_action() {
                Ok(act) => decision.push_action(act),
                Err(r) => decision.refusals.push(*r),
            },
        }
        *out_slot = Box::into_raw(Box::new(SiftRsPlanDecision { inner: decision }));
        Ok(())
    })
}
