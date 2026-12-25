use sift_f2_preagg::global_finish::{
    GLOBAL_GEN, GlobalStep, RootState, SiftGlobalTally, carried_by_partial_step, keep_root,
};
use sift_f2_wire::caps::SIFT_DERIVED_CONTRIB_NODE;

fn tally(retained: i32, added: i32) -> SiftGlobalTally {
    let mut t = SiftGlobalTally::default();
    (0..retained).for_each(|_| t.add(1, 10, true));
    (0..added).for_each(|_| t.add(1, 20, false));
    t
}

#[test]
fn partial_steps_keep_the_root_only_when_nothing_moved() {
    assert!(keep_root(false, false, 0, 0) && !keep_root(false, false, 1, 0));
    assert!(carried_by_partial_step(GLOBAL_GEN, 0, true));
    assert!(!carried_by_partial_step(
        GLOBAL_GEN,
        SIFT_DERIVED_CONTRIB_NODE,
        false
    ));
    assert!(carried_by_partial_step(1, SIFT_DERIVED_CONTRIB_NODE, false));
}

#[test]
fn step_picks_the_cheapest_way_to_the_new_root() {
    let prior = RootState {
        incremental: true,
        has_prior: true,
        old_members: 3,
        ..RootState::default()
    };
    let shrunk = RootState {
        incremental: false,
        ..prior
    };
    let cases = [
        (tally(3, 0), prior, GlobalStep::Reuse),
        (tally(0, 0), shrunk, GlobalStep::Drop),
        (tally(2, 0), shrunk, GlobalStep::SubtractMembers),
        (
            tally(2, 0),
            RootState {
                merge_only: true,
                ..shrunk
            },
            GlobalStep::Merge,
        ),
        (
            tally(3, 0),
            RootState { deltas: 1, ..prior },
            GlobalStep::SubtractRows,
        ),
        (tally(3, 1), prior, GlobalStep::Merge),
    ];
    for (t, state, want) in cases {
        assert_eq!(t.step(state), want, "{t:?} {state:?}");
    }
}

#[test]
fn tally_tracks_members_and_merge_inputs() {
    let t = tally(2, 1);
    assert_eq!(
        (t.total_nrows, t.largest, t.retained, t.added),
        (3, 20, 2, 1)
    );
    assert!(t.incremental(3, 1, true) && !t.incremental(3, 0, true));
    assert_eq!((t.merge_inputs(true), t.merge_inputs(false)), (2, 3));
}
