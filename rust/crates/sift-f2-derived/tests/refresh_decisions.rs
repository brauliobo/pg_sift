use sift_f2_derived::host_io::ledger_queries::compute_full_part_dirty_rows;
use sift_f2_derived::orchestrate::{
    LedgerFacts, PublishDiff, Reclaim, SiftDerivedRun, TRIG_BASE_DV, TRIG_BASE_L0, TRIG_LOOKUP_JOURNAL, TRIG_NONE,
    needs_refresh_by_state, parallel_admission, publish_needed, reclaim_floor, reclaim_owed, refresh_trigger,
    schedule_due,
};
use sift_f2_derived::parallel::PartDisp;
use sift_f2_wire::abi_consts::derived_cube::{
    SIFT_DREBUILD_COL_DELTA, SIFT_DREBUILD_DICT_OR_META, SIFT_DREBUILD_DV, SIFT_DREBUILD_FULL_PART,
    SIFT_DREBUILD_LINEAGE, SIFT_DREBUILD_LOOKUP, SIFT_DREBUILD_NEW_PART, SIFT_DREBUILD_UNSETTLED_DV,
};
use sift_f2_wire::caps::{SiftDerivedLinkMode, SiftDerivedState};

fn complete() -> LedgerFacts {
    LedgerFacts {
        v3: true,
        state: SiftDerivedState::Ready as u8,
        synced_version: 3,
        validated_version: 3,
        validated_count: 2,
        records: 2,
        ..LedgerFacts::default()
    }
}

#[test]
fn trigger_keeps_an_earlier_cause_else_names_the_rebuild() {
    let cases = [
        ((TRIG_BASE_DV, SIFT_DREBUILD_NEW_PART), TRIG_BASE_DV),
        ((TRIG_NONE, 0), TRIG_NONE),
        ((TRIG_NONE, SIFT_DREBUILD_NEW_PART | SIFT_DREBUILD_LOOKUP), TRIG_BASE_L0),
        ((TRIG_NONE, SIFT_DREBUILD_LOOKUP), TRIG_LOOKUP_JOURNAL),
        ((TRIG_NONE, 1 << 2), TRIG_BASE_DV),
    ];
    for ((current, reasons), want) in cases {
        assert_eq!(refresh_trigger(current, reasons), want);
    }
}

#[test]
fn parallel_admission_fills_the_cap_or_one_part_per_participant() {
    let sizes = [10u64; 6];
    let take = |full, cap, workers| parallel_admission(sizes.into_iter(), full, cap, workers);
    assert_eq!(take(true, 0, 0), 6);
    assert_eq!(take(false, 25, 0), 3);
    assert_eq!(take(false, 0, 2), 3);
    assert_eq!(take(false, 0, 0), 0);
}

#[test]
fn carried_parts_mark_work_left_inside_the_window() {
    let run = |disp: PartDisp, outside| {
        let mut r = SiftDerivedRun::default();
        r.carried(disp as u8, outside);
        (r.did_work, r.more, r.remaining_after)
    };
    assert_eq!(run(PartDisp::UnsettledCarry, false), (true, false, false));
    assert_eq!(run(PartDisp::DeferredCarry, false), (false, true, true));
    assert_eq!(run(PartDisp::DeferredPending, true), (false, true, false));
    assert_eq!(run(PartDisp::CleanCarry, false), (false, false, false));
}

#[test]
fn ledger_facts_gate_shortcuts() {
    let f = complete();
    assert!(f.epochs_checkable(2) && !f.epochs_checkable(1));
    assert!(f.epochs_at(3) && !f.epochs_at(4));
    assert!(!LedgerFacts { has_dv: true, ..f }.epochs_at(3));
    assert!(f.can_skip_unchanged() && f.defers_to_backpressure());
    let resuming = LedgerFacts { resume_gen: 1, ..f };
    assert!(!resuming.can_skip_unchanged() && !resuming.defers_to_backpressure());
    assert!(!f.watermark_stale(2, true));
    assert!(f.watermark_stale(3, true) && f.watermark_stale(2, false));
    assert!(resuming.watermark_stale(2, true));
}

#[test]
fn scheduling_applies_to_empty_granule_indexes_only() {
    let empty = LedgerFacts {
        link_mode: SiftDerivedLinkMode::GranuleLinks as u8,
        state: SiftDerivedState::Building as u8,
        ..LedgerFacts::default()
    };
    assert!(empty.granule_links() && empty.building());
    assert!(schedule_due(true, false, false, true, &empty));
    assert!(!schedule_due(true, true, true, true, &empty));
    assert!(!schedule_due(true, false, true, false, &empty));
    assert!(!schedule_due(true, false, true, true, &complete()));
}

#[test]
fn state_alone_answers_refresh_need_when_it_can() {
    let ready = SiftDerivedState::Ready as u8;
    let detached = SiftDerivedState::Detached as u8;
    let building = SiftDerivedState::Building as u8;
    let cases = [
        ((0, true, false, false), Some(true)),
        ((building, false, false, true), Some(false)),
        ((ready, false, false, true), Some(false)),
        ((detached, false, true, false), Some(true)),
        ((detached, false, true, true), Some(false)),
        ((ready, false, true, true), None),
    ];
    for ((state, build, mode, check), want) in cases {
        assert_eq!(needs_refresh_by_state(state, build, mode, check), want, "{state}");
    }
}

#[test]
fn publish_and_reclaim_follow_what_changed() {
    let same = PublishDiff { records_same: true, ..PublishDiff::default() };
    let synced = PublishDiff { synced_changed: true, ..same };
    assert!(!publish_needed(same, &complete()));
    assert!(!publish_needed(synced, &complete()));
    assert!(publish_needed(synced, &LedgerFacts::default()));
    assert!(publish_needed(PublishDiff { full_rebuild: true, ..synced }, &complete()));
    assert!(publish_needed(PublishDiff { totals_changed: true, ..same }, &complete()));

    let clean = Reclaim::default();
    let bloated = Reclaim { bloated: true, ..clean };
    assert!(!reclaim_owed(clean, true, true));
    assert!(reclaim_owed(clean, false, true) && reclaim_owed(clean, true, false));
    assert!(reclaim_owed(bloated, true, true));
    assert_eq!(reclaim_floor(clean, true, 9), 9);
    assert_eq!(reclaim_floor(bloated, true, 9), 0);
    assert_eq!(reclaim_floor(clean, false, 9), 0);
}

#[test]
fn full_part_rebuild_counts_every_row_a_reason_dirties() {
    let whole_part = [SIFT_DREBUILD_LOOKUP, SIFT_DREBUILD_DICT_OR_META, SIFT_DREBUILD_COL_DELTA];
    let dead_only = [SIFT_DREBUILD_DV, SIFT_DREBUILD_UNSETTLED_DV, SIFT_DREBUILD_LINEAGE];
    for (reasons, dirty) in [(whole_part, 500), (dead_only, 0)] {
        for reason in reasons {
            let got = compute_full_part_dirty_rows(true, 500, 0, 0, 0, reason, false);
            assert_eq!(got, (dirty, reason | SIFT_DREBUILD_FULL_PART), "reason {reason}");
        }
    }
}
