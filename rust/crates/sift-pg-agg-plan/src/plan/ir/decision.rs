use crate::plan::abi::ir::{SiftRsCatalog, SiftRsPlanDecision, SiftRsPlannerConfig, SiftRsQueryIr};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_plan_ir::PlanDecision;
use sift_planner::{PlannerConfig, plan_query};
use sift_scope_plan::{ScopePlanChoice, plan_scope};
fn plan_decision(
    name: &'static str,
    ir: Option<&SiftRsQueryIr>,
    catalog: Option<&SiftRsCatalog>,
    slot: Option<&mut *mut SiftRsPlanDecision>,
    build: impl FnOnce(&SiftRsQueryIr, &SiftRsCatalog) -> PlanDecision,
) -> Result<(), SiftError> {
    let ir = ir.ok_or_else(|| SiftError::invalid(format!("{name}: ir is null")))?;
    let catalog = catalog.ok_or_else(|| SiftError::invalid(format!("{name}: catalog is null")))?;
    let slot = slot.ok_or_else(|| SiftError::invalid(format!("{name}: out is null")))?;
    *slot = Box::into_raw(Box::new(SiftRsPlanDecision {
        inner: build(ir, catalog),
    }));
    Ok(())
}
pub unsafe fn sift_rs_plan_query(
    ir: *const SiftRsQueryIr,
    catalog: *const SiftRsCatalog,
    cfg: *const SiftRsPlannerConfig,
    out: *mut *mut SiftRsPlanDecision,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            plan_decision(
                "sift_rs_plan_query",
                ir.as_ref(),
                catalog.as_ref(),
                out.as_mut(),
                |ir_ref, cat_ref| {
                    let pcfg = cfg
                        .as_ref()
                        .copied()
                        .map_or_else(PlannerConfig::default, PlannerConfig::from);
                    plan_query(&ir_ref.inner, &cat_ref.inner, &pcfg)
                },
            )
        })
    }
}
pub unsafe fn sift_rs_plan_scope(
    ir: *const SiftRsQueryIr,
    catalog: *const SiftRsCatalog,
    out: *mut *mut SiftRsPlanDecision,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            plan_decision(
                "sift_rs_plan_scope",
                ir.as_ref(),
                catalog.as_ref(),
                out.as_mut(),
                |ir_ref, cat_ref| {
                    let mut decision = PlanDecision::empty();
                    decision.diagnostics.scope_checks = 1;
                    match plan_scope(&ir_ref.inner, &cat_ref.inner) {
                        ScopePlanChoice::Fallback(r) => decision.refusals.push(r),
                        choice => match choice.into_action() {
                            Ok(act) => decision.push_action(act),
                            Err(r) => decision.refusals.push(*r),
                        },
                    }
                    decision
                },
            )
        })
    }
}
