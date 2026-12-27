//! Live `plan_query` / `plan_scope` invocation and `PlanDecision` accessors.

use crate::plan::abi::ir::{SiftRsCatalog, SiftRsPlanDecision, SiftRsPlannerConfig, SiftRsQueryIr};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_plan_ir::PlanDecision;
use sift_planner::{PlannerConfig, plan_query};
use sift_scope_plan::{ScopePlanChoice, plan_scope};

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
    let _f = || {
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
    };
    unsafe { crate::guard::run_ffi(err, _f) }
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
    let _f = || {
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
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}
