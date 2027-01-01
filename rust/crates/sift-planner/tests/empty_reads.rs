use sift_planner::join::{
    empty_reads::{
        EmptyPathStep, SAGG_EMPTY_FIRST, SAGG_EMPTY_NONE, SAGG_EMPTY_UNKNOWN, STEP_GATHER, STEP_JOIN,
        eval_empty_reads_all,
    },
    order_plan::{JOIN_KIND_HASH, JOIN_KIND_NEST},
    shape_plan::RelSet,
};

#[test]
fn first_fact_row_requires_serial_agreement() {
    let first = EmptyPathStep {
        step_kind: STEP_JOIN,
        join_kind: JOIN_KIND_HASH,
        outer: true,
        outer_first: true,
        s_fact_serial_seq_scan: true,
        o_rels: RelSet::singleton(2),
        ..Default::default()
    };
    let serial = vec![first, EmptyPathStep::default()];
    let mut gathered = vec![EmptyPathStep { step_kind: STEP_GATHER, ..Default::default() }];
    gathered.extend_from_slice(&serial);
    let regular = std::slice::from_ref(&serial);
    for (paths, partial, expected) in [
        (regular, &[][..], SAGG_EMPTY_FIRST),
        (regular, regular, SAGG_EMPTY_UNKNOWN),
        (std::slice::from_ref(&gathered), &[], SAGG_EMPTY_UNKNOWN),
        (&[], &[], SAGG_EMPTY_UNKNOWN),
    ] {
        assert_eq!(eval_empty_reads_all(paths, partial, false, false, true).reads, expected);
    }
}

#[test]
fn skipped_dimensions_must_agree_across_paths() {
    let path = |id| {
        vec![
            EmptyPathStep {
                step_kind: STEP_JOIN,
                join_kind: JOIN_KIND_NEST,
                outer_first: true,
                o_param_null: true,
                o_rels: RelSet::singleton(id),
                ..Default::default()
            },
            EmptyPathStep::default(),
        ]
    };
    let same = eval_empty_reads_all(&[path(70)], &[path(70)], false, false, true);
    assert_eq!(same.reads, SAGG_EMPTY_NONE);
    assert_eq!(same.none_rels, RelSet::singleton(70));
    let mixed = eval_empty_reads_all(&[path(70), path(2)], &[], false, false, true);
    assert_eq!(mixed.reads, SAGG_EMPTY_UNKNOWN);
    assert!(mixed.none_rels.is_empty());
}
