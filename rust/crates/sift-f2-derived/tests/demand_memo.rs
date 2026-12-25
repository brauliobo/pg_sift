use sift_f2_derived::demand::{Demands, Ring, SiftDerivedDemand};

#[test]
fn subtransaction_rows_follow_abort_and_commit() {
    let mut d = Demands::new();
    assert!(d.note(20, 1, 1, 5, false));
    assert!(!d.note(20, 2, 2, 7, false));
    assert!(!d.note(20, 4, 2, 3, false));
    assert!(d.note(10, 8, 1, 0, false));
    let first = d.next_after(0).unwrap();
    assert_eq!((first.base, first.changes, first.dirty), (10, 8, 0));
    assert_eq!(
        d.next_after(10).map(|r| (r.changes, r.dirty)),
        Some((7, 15))
    );
    d.commit_sub(2, 1);
    d.abort_sub(2);
    assert_eq!(d.next_after(10).map(|r| r.dirty), Some(15));
    d.abort_sub(1);
    assert_eq!(d.next_after(10).map(|r| (r.changes, r.dirty)), Some((0, 0)));
    assert_eq!(d.next_after(20), None);
}

#[test]
fn journal_demands_carry_no_change_bits() {
    let mut d = Demands::new();
    d.note(5, 3, 1, 4, true);
    let want = SiftDerivedDemand {
        base: 5,
        changes: 0,
        dirty: 4,
        journal: true,
    };
    assert_eq!(d.next_after(0), Some(want));
}

#[test]
fn ring_replaces_the_same_key_else_the_oldest() {
    let mut ring: Ring<u32, u32, 2> = Ring::new();
    for (k, v) in [(1, 10), (2, 20), (1, 11)] {
        ring.put(k, v, |&held| held == k);
    }
    assert_eq!(ring.find(|&k| k == 1), Some(11));
    ring.put(3, 30, |&held| held == 3);
    assert_eq!(ring.find(|&k| k == 1), None);
    assert_eq!(ring.find(|&k| k == 2), Some(20));
    assert_eq!(ring.find(|&k| k == 3), Some(30));
}
