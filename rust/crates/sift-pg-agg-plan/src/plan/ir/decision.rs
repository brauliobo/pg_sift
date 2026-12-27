use crate::plan::abi::ir::{SiftRsCatalog, SiftRsPlanDecision, SiftRsPlannerConfig, SiftRsQueryIr};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_plan_ir::PlanDecision;
use sift_planner::{PlannerConfig, plan_query};
use sift_scope_plan::{ScopePlanChoice, plan_scope};
pub unsafe extern "C" fn sift_rs_plan_query(
    ir: *const SiftRsQueryIr,
    catalog: *const SiftRsCatalog,
    cfg: *const SiftRsPlannerConfig,
    out: *mut *mut SiftRsPlanDecision,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _f = || {
        let ir_ref = unsafe { ir.as_ref() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_rs_plan_query: ir is null".to_owned(),
        })?;
        let cat_ref = unsafe { catalog.as_ref() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_rs_plan_query: catalog is null".to_owned(),
        })?;
        let pcfg = unsafe { cfg.as_ref() }
            .copied()
            .map_or_else(PlannerConfig::default, PlannerConfig::from);
        let out_slot = unsafe { out.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_rs_plan_query: out is null".to_owned(),
        })?;
        let decision = plan_query(&ir_ref.inner, &cat_ref.inner, &pcfg);
        *out_slot = Box::into_raw(Box::new(SiftRsPlanDecision { inner: decision }));
        Ok(())
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}
pub unsafe extern "C" fn sift_rs_plan_scope(
    ir: *const SiftRsQueryIr,
    catalog: *const SiftRsCatalog,
    out: *mut *mut SiftRsPlanDecision,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _f = || {
        let ir_ref = unsafe { ir.as_ref() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_rs_plan_scope: ir is null".to_owned(),
        })?;
        let cat_ref = unsafe { catalog.as_ref() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_rs_plan_scope: catalog is null".to_owned(),
        })?;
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
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}
