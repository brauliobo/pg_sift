use sift_f2_derived::orchestrate::SiftDerivedRun;
use sift_f2_derived::parallel::{DEFER_BUDGET, PartDisp, PartPlanFlags};
use sift_f2_derived::refresh::serial::SerialRefresh;

const DIRTY: PartPlanFlags = PartPlanFlags {
    reuse: false,
    unsettled_carry: false,
    has_old: true,
    covered: true,
    has_lineage: false,
    before_cursor: false,
    after_target: false,
    budget_deferred: false,
};

fn worked() -> SerialRefresh {
    let mut step = SerialRefresh::default();
    step.built(false, false);
    step
}

#[test]
fn a_waiter_ends_the_step_busy() {
    let mut step = worked();
    assert!(!step.stop_for_waiter(false));
    assert_eq!((step.busy, step.defer_reasons), (false, 0));
    assert!(step.stop_for_waiter(true));
    assert_eq!((step.busy, step.defer_reasons), (true, 1 << 1));
}

#[test]
fn a_yield_before_any_work_ends_busy() {
    let mut step = SerialRefresh::default();
    assert!(!step.enter_part(false, || true));
    assert!(step.busy);
}

#[test]
fn a_yield_after_little_work_is_not_even_asked_for() {
    let mut step = worked();
    assert!(step.enter_part(false, || unreachable!()));
    assert_eq!(step.place(DIRTY, || false), PartDisp::Rebuild);
}

#[test]
fn a_yield_after_enough_work_defers_the_rest() {
    let mut entered = worked();
    assert!(entered.enter_part(true, || true));
    let mut left = worked();
    left.leave_part(true, || true);
    for mut step in [entered, left] {
        assert!(step.enter_part(true, || unreachable!()));
        assert_eq!(step.place(DIRTY, || unreachable!()), PartDisp::DeferredCarry);
        assert_eq!(step.defer_reasons, DEFER_BUDGET);
        let want = SiftDerivedRun { more: true, remaining_after: true, did_work: true };
        assert_eq!((step.run, step.busy), (want, false));
    }
}

#[test]
fn the_first_dirty_part_is_built_even_over_budget() {
    let mut step = SerialRefresh::default();
    assert_eq!(step.place(DIRTY, || true), PartDisp::Rebuild);
    step.built(false, false);
    assert_eq!(step.place(DIRTY, || true), PartDisp::DeferredCarry);
}

#[test]
fn a_part_cut_short_leaves_work() {
    let mut step = SerialRefresh::default();
    step.built(true, true);
    assert_eq!((step.run.more, step.parts_done), (true, 1));
    assert_eq!(step.defer_reasons, DEFER_BUDGET);
    assert_eq!(step.place(DIRTY, || false), PartDisp::DeferredCarry);
}
