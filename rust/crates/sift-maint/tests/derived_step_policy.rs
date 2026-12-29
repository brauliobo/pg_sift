use sift_maint::step_policy::{
    DERIVED_STEP_MIN_BYTES, derived_ledger_should_spool, derived_runtime_yield_amortized,
    derived_should_cap_yield_for_p0, derived_step_amortized, derived_step_work_floor,
};

#[test]
fn derived_cap_yield_respects_active_p0_capacity() {
    assert!(!derived_should_cap_yield_for_p0(2, 1, 1, 1));
    assert!(!derived_should_cap_yield_for_p0(4, 2, 1, 2));
    assert!(derived_should_cap_yield_for_p0(1, 1, 0, 1));
    assert!(derived_should_cap_yield_for_p0(2, 1, 0, 1));
    assert!(derived_should_cap_yield_for_p0(4, 1, 2, 2));
    assert!(derived_should_cap_yield_for_p0(2, 0, 1, 1));
}

#[test]
fn derived_amortization_scales_with_ledger_and_budget() {
    assert_eq!(derived_step_work_floor(0, 0), (1, DERIVED_STEP_MIN_BYTES));
    assert_eq!(
        derived_step_work_floor(49_000, 32 * 1024 * 1024),
        (64, 49_000 * 384 / 4)
    );
    assert!(!derived_step_amortized(
        49_000,
        1,
        16 * 1024,
        0,
        32 * 1024 * 1024
    ));
    assert!(derived_step_amortized(49_000, 64, 0, 0, 32 * 1024 * 1024));
    assert!(derived_step_amortized(
        49_000,
        1,
        5 * 1024 * 1024,
        0,
        32 * 1024 * 1024
    ));
    assert!(!derived_runtime_yield_amortized(
        16 * 1024,
        32 * 1024 * 1024
    ));
    assert!(derived_runtime_yield_amortized(
        4 * 1024 * 1024,
        32 * 1024 * 1024
    ));
    assert!(derived_runtime_yield_amortized(0, 0));
}

#[test]
fn derived_spool_threshold_prefers_ram_within_budget() {
    let cap = 32 * 1024 * 1024;
    assert!(!derived_ledger_should_spool(0, 384, cap));
    assert!(!derived_ledger_should_spool(49_000, 384, cap));
    assert!(!derived_ledger_should_spool(87_381, 384, cap));
    assert!(derived_ledger_should_spool(87_382, 384, cap));
    assert!(derived_ledger_should_spool(1, 384, 0));
    assert!(derived_ledger_should_spool(u64::MAX, 384, u64::MAX));
}
