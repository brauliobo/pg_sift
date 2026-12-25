//! Live C-ABI FFI exports replacing `src/col/f2/derived/build_budget.c`.
//!
//! Backed by `#![forbid(unsafe_code)]` `sift-f2-derived::dir_codec` and
//! ABI-verified `SiftDerivedBuildPrefix`.

use crate::maint_pg_ffi::pace_crash::sift_f2_step_budget;
use crate::maint_pg_ffi::runtime::sift_maint_step_active;
use crate::maint_pg_ffi::runtime::sift_maint_step_bytes;
use crate::maint_pg_ffi::runtime::sift_maint_step_spent;
use crate::maint_pg_ffi::vacuum::sift_vacuum_rewrite_cap;
use crate::r3_core_ffi::progress_ops::sift_progress_build_reused;
use crate::r3_core_ffi::progress_ops::sift_progress_build_rows;
use sift_f2_derived::dir_codec::{compute_step_cap, is_budget_hit};

use super::derived_abi::SiftDerivedBuildPrefix;

/// Computes the per-step byte cap for derived index builds/refreshes.
#[unsafe(no_mangle)]
pub extern "C" fn sift_derived_step_cap(
    budget: u64,
    building: bool,
    has_build: bool,
    budgeted: bool,
    _is_global: bool,
) -> u64 {
    if !budgeted {
        return 0;
    }
    // SAFETY: pure C getters reading backend step/vacuum state (never throw).
    let (step_active, vac_cap, step_budget, step_spent) = unsafe {
        let active = sift_maint_step_active();
        let vac = sift_vacuum_rewrite_cap();
        let (sb, spent) = if active {
            (sift_f2_step_budget(), sift_maint_step_bytes())
        } else {
            (0, 0)
        };
        (active, vac, sb, spent)
    };
    compute_step_cap(
        budget,
        building,
        has_build,
        budgeted,
        vac_cap,
        step_active,
        step_budget,
        step_spent,
    )
}

/// Returns true if the current derived build step has exhausted its scan or maintenance budget.
///
/// # Safety
/// `build` must point to a valid `SiftDerivedBuild`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_budget_hit(build: *const SiftDerivedBuildPrefix) -> bool {
    // SAFETY: `build` is valid per caller contract (null-checked).
    let Some(b) = (unsafe { build.as_ref() }) else {
        return false;
    };
    // SAFETY: pure C getters (never throw).
    let (step_active, step_spent) = unsafe {
        let active = sift_maint_step_active();
        let spent = active && sift_maint_step_spent(sift_f2_step_budget());
        (active, spent)
    };
    is_budget_hit(b.scan_cap, b.scanned_bytes, step_active, step_spent)
}

/// Yields the derived build step at `next_granule` if the budget has been hit.
///
/// # Safety
/// `build` must point to a valid writable `SiftDerivedBuild`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_budget_yield(
    build: *mut SiftDerivedBuildPrefix,
    next_granule: u32,
) -> bool {
    // SAFETY: `build` is valid and writable per caller contract.
    let Some(b) = (unsafe { build.as_mut() }) else {
        return false;
    };
    if b.no_yield {
        return false;
    }
    // SAFETY: `b` is a valid `SiftDerivedBuildPrefix`.
    if !unsafe { sift_derived_budget_hit(core::ptr::from_ref(b)) } {
        return false;
    }
    b.yielded = true;
    b.yield_granule = next_granule;
    true
}

/// Reports processed rows to the build progress tracker.
///
/// # Safety
/// `build` must point to a valid writable `SiftDerivedBuild`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_progress_rows(build: *mut SiftDerivedBuildPrefix, rows: u64) {
    // SAFETY: `build` is valid and writable per caller contract.
    let Some(b) = (unsafe { build.as_mut() }) else {
        return;
    };
    if !b.report_progress || rows == 0 {
        return;
    }
    b.progress_rows = b.progress_rows.wrapping_add(rows);
    sift_progress_build_rows(rows.min(u64::from(u32::MAX)) as u32);
}

/// Reports the rows a part decoded beyond those its build already reported.
///
/// # Safety
/// `build` must point to a valid writable `SiftDerivedBuild`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_progress_decoded(
    build: *mut SiftDerivedBuildPrefix,
    rescanned_before: u64,
    progress_before: u64,
) {
    // SAFETY: `build` is valid per caller contract (null-checked).
    let Some(b) = (unsafe { build.as_ref() }) else {
        return;
    };
    let decoded = b.base_rows_rescanned.saturating_sub(rescanned_before);
    let reported = b.progress_rows.saturating_sub(progress_before);
    // SAFETY: `build` is valid and writable.
    unsafe { sift_derived_progress_rows(build, decoded.saturating_sub(reported)) };
}

/// Reports copied (reused) rows to the build progress tracker.
///
/// # Safety
/// `build` must point to a valid writable `SiftDerivedBuild`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_progress_copied(
    build: *mut SiftDerivedBuildPrefix,
    rows: u64,
) {
    if rows == 0 {
        return;
    }
    // SAFETY: `build` is valid and writable per caller contract.
    let Some(b) = (unsafe { build.as_mut() }) else {
        return;
    };
    b.copied_rows = b.copied_rows.wrapping_add(rows);
    if b.report_progress {
        sift_progress_build_reused(rows, 0);
    }
}

/// Reports carried (reused) rows to the build progress tracker.
///
/// # Safety
/// `build` must point to a valid writable `SiftDerivedBuild`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_progress_carried(
    build: *mut SiftDerivedBuildPrefix,
    rows: u64,
) {
    if rows == 0 {
        return;
    }
    // SAFETY: `build` is valid and writable per caller contract.
    let Some(b) = (unsafe { build.as_mut() }) else {
        return;
    };
    b.carried_rows = b.carried_rows.wrapping_add(rows);
    if b.report_progress {
        sift_progress_build_reused(0, rows);
    }
}
