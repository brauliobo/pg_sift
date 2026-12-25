//! Unit tests for `sift-quarantine::orch`.

use sift_quarantine::QuarSkip;
use sift_quarantine::orch::{
    ERRCODE_FEATURE_NOT_SUPPORTED, ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE, PersistWriteStep,
    SIFT_FMT_KNOWN, SIFT_META_QUARANTINED, can_ask_persist, can_check_needs_mark,
    can_persist_before_write, plan_persist_before_write, should_record_damage_sqlstate,
    should_retry_rows_after_reap, skip_refuses_unique_write, skip_wants_sync_persist,
};

#[test]
fn quarantine_orch_predicates() {
    assert!(can_check_needs_mark(true, false, false));
    assert!(!can_check_needs_mark(true, true, false));
    assert!(!can_check_needs_mark(true, false, true));

    assert!(can_ask_persist(false, true, false, false));
    assert!(!can_ask_persist(true, true, false, false));
    assert!(!can_ask_persist(false, false, false, false));
    assert!(!can_ask_persist(false, true, true, false));

    assert!(can_persist_before_write(
        false, false, false, false, false, false
    ));
    assert!(!can_persist_before_write(
        true, false, false, false, false, false
    ));
    assert!(!can_persist_before_write(
        false, true, false, false, false, false
    ));
    assert!(!can_persist_before_write(
        false, false, false, false, false, true
    ));

    assert_eq!(
        plan_persist_before_write(SIFT_FMT_KNOWN, SIFT_META_QUARANTINED, false),
        PersistWriteStep::AlreadyFlagged
    );
    assert_eq!(
        plan_persist_before_write(SIFT_FMT_KNOWN, 0, true),
        PersistWriteStep::FlagNow
    );
    assert_eq!(
        plan_persist_before_write(SIFT_FMT_KNOWN, 0, false),
        PersistWriteStep::Skip
    );
    assert_eq!(
        plan_persist_before_write(2, 0, true),
        PersistWriteStep::Skip
    );

    assert!(!should_record_damage_sqlstate(
        ERRCODE_FEATURE_NOT_SUPPORTED,
        ERRCODE_FEATURE_NOT_SUPPORTED,
        ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE
    ));
    assert!(should_record_damage_sqlstate(
        999,
        ERRCODE_FEATURE_NOT_SUPPORTED,
        ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE
    ));

    assert!(skip_wants_sync_persist(QuarSkip::Write, false));
    assert!(!skip_wants_sync_persist(QuarSkip::Write, true));
    assert!(!skip_wants_sync_persist(QuarSkip::Vacuum, false));
    assert!(skip_refuses_unique_write(QuarSkip::Write, true));
    assert!(!skip_refuses_unique_write(QuarSkip::Scan, true));

    assert!(should_retry_rows_after_reap(true, true, false, 1));
    assert!(!should_retry_rows_after_reap(true, true, true, 1));
    assert!(!should_retry_rows_after_reap(true, true, false, 0));
}
