use crate::plan::abi::ir::{SiftRsCatalog, SiftRsPlanDecision, SiftRsPlannerConfig, SiftRsQueryIr};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_plan_ir::PlanDecision;
use sift_planner::{PlannerConfig, plan_query};
use sift_scope_plan::{ScopePlanChoice, plan_scope};
unsafe fn run_plan_decision(
    name: &'static str,
    ir: *const SiftRsQueryIr,
    catalog: *const SiftRsCatalog,
    out: *mut *mut SiftRsPlanDecision,
    err: &mut SiftErrBuf,
    build: impl FnOnce(&SiftRsQueryIr, &SiftRsCatalog) -> PlanDecision,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let ir_ref = ir
                .as_ref()
                .ok_or_else(|| SiftError::invalid(format!("{name}: ir is null")))?;
            let cat_ref = catalog
                .as_ref()
                .ok_or_else(|| SiftError::invalid(format!("{name}: catalog is null")))?;
            let out_slot = out
                .as_mut()
                .ok_or_else(|| SiftError::invalid(format!("{name}: out is null")))?;
            *out_slot = Box::into_raw(Box::new(SiftRsPlanDecision {
                inner: build(ir_ref, cat_ref),
            }));
            Ok(())
        })
    }
}
pub unsafe fn sift_rs_plan_query(
    ir: *const SiftRsQueryIr,
    catalog: *const SiftRsCatalog,
    cfg: *const SiftRsPlannerConfig,
    out: *mut *mut SiftRsPlanDecision,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_plan_decision(
            "sift_rs_plan_query",
            ir,
            catalog,
            out,
            err,
            |ir_ref, cat_ref| {
                let pcfg = cfg
                    .as_ref()
                    .copied()
                    .map_or_else(PlannerConfig::default, PlannerConfig::from);
                plan_query(&ir_ref.inner, &cat_ref.inner, &pcfg)
            },
        )
    }
}
pub unsafe fn sift_rs_plan_scope(
    ir: *const SiftRsQueryIr,
    catalog: *const SiftRsCatalog,
    out: *mut *mut SiftRsPlanDecision,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_plan_decision(
            "sift_rs_plan_scope",
            ir,
            catalog,
            out,
            err,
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
    }
}
