use crate::host::{
    sift_f2_step_budget, sift_maint_step_active, sift_maint_step_bytes, sift_maint_step_spent,
    sift_progress_build_reused, sift_progress_build_rows, sift_vacuum_rewrite_cap,
};
use crate::preagg::derived::abi::SiftDerivedBuildPrefix;
use sift_f2_derived::dir_codec::{ComputeStepCapArgs, compute_step_cap, is_budget_hit};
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
        let (sb, spent) = if active {
            (sift_f2_step_budget(), sift_maint_step_bytes())
        } else {
            (0, 0)
        };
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
pub(crate) unsafe fn sift_derived_budget_hit(build: *const SiftDerivedBuildPrefix) -> bool {
    let Some(b) = (unsafe { build.as_ref() }) else {
        return false;
    };
    let (step_active, step_spent) = {
        let active = sift_maint_step_active();
        let spent = active && sift_maint_step_spent(sift_f2_step_budget());
        (active, spent)
    };
    is_budget_hit(b.scan_cap, b.scanned_bytes, step_active, step_spent)
}
pub(crate) unsafe fn sift_derived_budget_yield(
    build: *mut SiftDerivedBuildPrefix,
    next_granule: u32,
) -> bool {
    unsafe {
        let Some(b) = build.as_mut() else {
            return false;
        };
        if b.no_yield || !sift_derived_budget_hit(core::ptr::from_ref(b)) {
            return false;
        }
        b.yielded = true;
        b.yield_granule = next_granule;
        true
    }
}
pub(crate) unsafe fn sift_derived_progress_rows(build: *mut SiftDerivedBuildPrefix, rows: u64) {
    let Some(b) = (unsafe { build.as_mut() }) else {
        return;
    };
    if !b.report_progress || rows == 0 {
        return;
    }
    b.progress_rows = b.progress_rows.wrapping_add(rows);
    sift_progress_build_rows(rows.min(u64::from(u32::MAX)) as u32);
}
pub(crate) unsafe fn sift_derived_progress_decoded(
    build: *mut SiftDerivedBuildPrefix,
    rescanned_before: u64,
    progress_before: u64,
) {
    unsafe {
        let Some(b) = build.as_ref() else {
            return;
        };
        let decoded = b.base_rows_rescanned.saturating_sub(rescanned_before);
        let reported = b.progress_rows.saturating_sub(progress_before);
        sift_derived_progress_rows(build, decoded.saturating_sub(reported));
    }
}
pub(crate) unsafe fn sift_derived_progress_copied(build: *mut SiftDerivedBuildPrefix, rows: u64) {
    if rows == 0 {
        return;
    }
    let Some(b) = (unsafe { build.as_mut() }) else {
        return;
    };
    b.copied_rows = b.copied_rows.wrapping_add(rows);
    if b.report_progress {
        sift_progress_build_reused(rows, 0);
    }
}
pub unsafe fn sift_derived_progress_carried(build: *mut SiftDerivedBuildPrefix, rows: u64) {
    if rows == 0 {
        return;
    }
    let Some(b) = (unsafe { build.as_mut() }) else {
        return;
    };
    b.carried_rows = b.carried_rows.wrapping_add(rows);
    if b.report_progress {
        sift_progress_build_reused(0, rows);
    }
}
