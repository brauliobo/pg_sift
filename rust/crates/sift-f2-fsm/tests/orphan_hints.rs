use sift_f2_fsm::sweep::{OrphanHints, RelLocator};

fn relations(count: u32) -> Vec<RelLocator> {
    (1..=count).map(|n| RelLocator::new(1663, 5, n)).collect()
}

fn due(hints: &OrphanHints, relation: RelLocator, swept: u32) -> bool {
    hints.pending(relation) || hints.shm_life() != swept
}

/// More failed writers than the table has slots: each relation stays due for a sweep until it was swept itself.
#[test]
fn a_sweep_of_one_relation_leaves_the_others_due() {
    let hints = OrphanHints::new(1);
    let (swept, relations) = (hints.shm_life(), relations(400));
    relations.iter().for_each(|&relation| hints.note_orphans(relation));
    assert!(relations.iter().all(|&relation| due(&hints, relation, swept)));

    let (&first, others) = relations.split_first().unwrap();
    let (life, hint) = (hints.shm_life(), hints.read(first));
    hints.clear(first, hint);
    assert!(!due(&hints, first, life));
    let forgotten = others.iter().filter(|&&relation| !due(&hints, relation, swept)).count();
    assert_eq!(forgotten, 0, "relations with orphans that no sweep will look at");
}

/// A writer that fails while its relation is swept makes it due again, also when its hint finds the table full.
#[test]
fn a_failure_during_a_sweep_is_not_forgotten() {
    for others in [0, 400] {
        let hints = OrphanHints::new(1);
        let swept = RelLocator::new(1663, 6, 1);
        hints.note_orphans(swept);
        let (life, hint) = (hints.shm_life(), hints.read(swept));
        hints.note_orphans(swept);
        relations(others).into_iter().for_each(|relation| hints.note_orphans(relation));
        hints.clear(swept, hint);
        assert!(due(&hints, swept, life), "{others} other relations");
    }
}

/// Relations that give their slot back never fill the table.
#[test]
fn cleared_slots_serve_other_relations() {
    let hints = OrphanHints::new(1);
    let life = hints.shm_life();
    for relation in relations(1000) {
        hints.note_orphans(relation);
        hints.clear(relation, hints.read(relation));
        assert!(!hints.pending(relation));
    }
    assert_eq!(hints.shm_life(), life);
}
