use crate::host::{sift_f2_step_budget, sift_maint_step_active, sift_maint_step_bytes, sift_vacuum_rewrite_cap};
use sift_f2_derived::dir_codec::{ComputeStepCapArgs, compute_step_cap};
pub(crate) fn sift_derived_step_cap(
    budget: u64,
    building: bool,
    has_build: bool,
    budgeted: bool,
    _is_global: bool,
) -> u64 {
    if !budgeted {
        return 0;
    }
    let (step_active, vac_cap, step_budget, step_spent) = {
        let active = sift_maint_step_active();
        let vac = sift_vacuum_rewrite_cap();
        let (sb, spent) = if active { (sift_f2_step_budget(), sift_maint_step_bytes()) } else { (0, 0) };
        (active, vac, sb, spent)
    };
    compute_step_cap(ComputeStepCapArgs {
        budget,
        building,
        has_build,
        budgeted,
        vac_cap,
        step_active,
        step_budget,
        step_spent,
    })
}
