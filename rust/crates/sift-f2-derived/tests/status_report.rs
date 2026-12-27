use sift_f2_derived::status::{
    DiagSizes, DueInput, SiftDerivedDirty, cached_diag_applies, maint_due, part_is_incremental,
    state_label, within_diag_budget,
};
use sift_f2_wire::caps::SiftDerivedState;

const READY: u8 = SiftDerivedState::Ready as u8;

#[test]
fn whole_parts_add_their_granules_rows_and_bytes() {
    let mut d = SiftDerivedDirty::default();
    d.add_part(0, 10, 100);
    d.add_part(3, 5, 50);
    assert_eq!(
        (
            d.dirty_parts,
            d.dirty_granules,
            d.dirty_rows,
            d.est_rewrite_bytes
        ),
        (2, 4, 15, 150)
    );
    assert!(d.quiet());
}

#[test]
fn lag_text_names_the_cause() {
    let exact = SiftDerivedDirty {
        exact: true,
        ..SiftDerivedDirty::default()
    };
    let behind = SiftDerivedDirty {
        base_behind: true,
        dirty_parts: 1,
        dirty_granules: 2,
        version_lag: 3,
        ..exact
    };
    let lookups = SiftDerivedDirty {
        dirty_parts: 1,
        dirty_granules: 2,
        lookup_dirty_parts: 1,
        lookup_dirty_granules: 2,
        ..exact
    };
    let text = |d: SiftDerivedDirty, scope, needs| d.lag_text(scope, needs, false, "join");
    assert_eq!(text(exact, false, false), None);
    assert!(
        text(behind, false, true)
            .unwrap()
            .contains("3 manifest version(s) behind")
    );
    assert!(
        text(lookups, false, false)
            .unwrap()
            .contains("lookup changes (join:")
    );
    assert!(
        exact
            .lag_text(true, false, true, "join")
            .unwrap()
            .ends_with("pairs relation")
    );
    let estimated = SiftDerivedDirty {
        col_delta_present: true,
        ..SiftDerivedDirty::default()
    };
    assert!(estimated.lag_asks_refresh(false) && !estimated.lag_asks_refresh(true));
    assert!(text(estimated, false, true).is_some());
    assert_eq!(text(estimated, false, false), None);
    assert!(exact.lag_asks_pairs(true, false) && !exact.lag_asks_pairs(false, false));
}

#[test]
fn diagnostics_walk_only_small_ledgers() {
    let small = DiagSizes {
        links: 512,
        base_partitions: 32,
        base_rows: 512,
        granule_rows: 1,
        epoch_pages: 1,
    };
    assert!(within_diag_budget(small));
    for big in [
        DiagSizes {
            links: 513,
            ..small
        },
        DiagSizes {
            base_partitions: 33,
            ..small
        },
        DiagSizes {
            base_rows: 513,
            ..small
        },
        DiagSizes {
            epoch_pages: 2,
            ..small
        },
    ] {
        assert!(!within_diag_budget(big), "{big:?}");
    }
}

#[test]
fn due_job_and_state_label_follow_the_ledger_state() {
    let idle = DueInput {
        state: READY,
        lagging: false,
        scope: false,
        reusable_blocks: 0,
        high_water: 100,
        rel_blocks: 100,
        tail_blocks: 0,
    };
    let d = SiftDerivedDirty::default();
    assert_eq!(maint_due(idle, &d), None);
    assert_eq!(
        maint_due(
            DueInput {
                lagging: true,
                scope: true,
                ..idle
            },
            &d
        ),
        Some(c"scope_refresh")
    );
    assert_eq!(
        maint_due(
            DueInput {
                reusable_blocks: 50,
                tail_blocks: 1,
                ..idle
            },
            &d
        ),
        Some(c"tail_shrink")
    );
    let stale = DueInput {
        state: SiftDerivedState::Stale as u8,
        ..idle
    };
    assert_eq!(maint_due(stale, &d), Some(c"derived_rebuild"));
    assert_eq!(state_label(READY, 1, true), c"failing");
    assert_eq!(state_label(READY, 0, true), c"maintaining");
    assert_eq!(state_label(READY, 0, false), c"ready");
    assert_eq!(state_label(0, 0, false), c"stale");
}

#[test]
fn incremental_parts_and_cached_diagnostics() {
    assert!(part_is_incremental(false, false, 4, 3));
    assert!(!part_is_incremental(false, false, 4, 4));
    assert!(part_is_incremental(true, false, 0, 0));
    let resume = SiftDerivedDirty {
        resume_pending: true,
        ..SiftDerivedDirty::default()
    };
    assert!(cached_diag_applies(true, &resume, 1, 2));
    assert!(!cached_diag_applies(
        true,
        &SiftDerivedDirty::default(),
        1,
        1
    ));
    assert!(cached_diag_applies(false, &resume, 2, 2));
}
