use sift_scope_plan::union_probe::sorted_subset_with_dirty;

#[test]
fn sorted_subset_exact_proper_and_missing() {
    let mut probed = Vec::new();
    assert!(sorted_subset_with_dirty(&[1, 3, 5], &[1, 3, 5], &[], |m| {
        probed.push(m);
        false
    }));
    assert!(probed.is_empty());

    assert!(sorted_subset_with_dirty(
        &[2, 5, 9],
        &[1, 2, 3, 5, 7, 9, 10],
        &[],
        |m| {
            probed.push(m);
            false
        }
    ));
    assert!(probed.is_empty());

    assert!(!sorted_subset_with_dirty(
        &[2, 4, 6],
        &[1, 2, 5, 6],
        &[6],
        |m| {
            probed.push(m);
            true
        }
    ));
    assert!(probed.is_empty());
}

#[test]
fn sorted_subset_dirty_empty_and_boundary_keys() {
    let mut probed = Vec::new();
    assert!(sorted_subset_with_dirty(
        &[1, 3, 7, 9],
        &[1, 2, 3, 9],
        &[3, 7],
        |m| {
            probed.push(m);
            true
        }
    ));
    assert_eq!(probed, vec![3, 7]);

    let mut probed2 = Vec::new();
    assert!(!sorted_subset_with_dirty(
        &[1, 3, 7, 9],
        &[1, 2, 3, 9],
        &[3, 7],
        |m| {
            probed2.push(m);
            m != 3
        }
    ));
    assert_eq!(probed2, vec![3]);

    assert!(sorted_subset_with_dirty(&[], &[], &[], |_| unreachable!()));
    assert!(sorted_subset_with_dirty(&[], &[1, 2], &[2], |_| {
        unreachable!()
    }));
    assert!(!sorted_subset_with_dirty(&[1], &[], &[], |_| true));
    assert!(sorted_subset_with_dirty(&[1], &[], &[1], |m| m == 1));
    assert!(!sorted_subset_with_dirty(&[1], &[], &[1], |_| false));

    let mut probed3 = Vec::new();
    assert!(sorted_subset_with_dirty(
        &[i64::MIN, i64::MIN, -1, 0, 0, i64::MAX, i64::MAX],
        &[i64::MIN, -1, i64::MAX],
        &[0, 0],
        |m| {
            probed3.push(m);
            m == 0
        }
    ));
    assert_eq!(probed3, vec![0]);

    assert!(!sorted_subset_with_dirty(
        &[i64::MIN, i64::MAX],
        &[i64::MIN],
        &[],
        |_| true
    ));
}
