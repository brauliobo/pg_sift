use sift_plan_ir::RefusalSlug;
use sift_plan_ir::field_descriptors::{FD_PLANSTATE_INITPLAN, FD_SORT_NULLSFIRST};
use sift_plan_ir::refusal_tracker::{ArmTracker, arm_detail, arm_why, slug_to_c_enum};

#[test]
fn refusal_tracker_save_restore_and_detail() {
    assert_eq!(FD_SORT_NULLSFIRST, 781);
    assert_eq!(FD_PLANSTATE_INITPLAN, 784);

    let mut tr = ArmTracker::default();
    let idx = tr.find_or_add_arm("single", 0);
    assert_eq!(idx, 0);
    tr.record_priced_spill("single", 10_000.0, 120.0, 100.0, 0.0, None);
    tr.record_cost_note("single", 120.0, "seq scan cheaper");
    assert_eq!(arm_why(&tr.arms[0]), slug_to_c_enum(RefusalSlug::Cost));
    let det = arm_detail(&tr.arms[0], true);
    assert!(det.is_some_and(|s| s.contains("sift_cost=120.00") && s.contains("seq scan cheaper")));

    let tok = tr.save_snapshot();
    assert_eq!(tr.arms.len(), 0);
    tr.push_trial_refusal("scope", 4, Some("trial"), 50.0, 40.0);
    tr.restore_snapshot(tok, Some("single"), 0, 130.0, 100.0);
    assert_eq!(tr.arms.len(), 1);
    assert_eq!(tr.arms[0].scan, 130.0);
}
