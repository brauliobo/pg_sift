use sift_host::StackVec;

#[test]
fn inline_push_pop_and_spill() {
    let mut v: StackVec<u64, 4> = StackVec::new();
    assert!(v.is_empty());
    assert!(!v.is_spilled());

    for i in 1..=4 {
        v.push(i);
    }
    assert_eq!(v.as_slice(), &[1, 2, 3, 4]);
    assert!(!v.is_spilled());

    v.push(5);
    assert!(v.is_spilled());
    assert_eq!(v.as_slice(), &[1, 2, 3, 4, 5]);
    assert_eq!(v.pop(), Some(5));
    assert_eq!(v.len(), 4);
}

#[test]
fn insert_remove_resize_and_extend() {
    let mut v: StackVec<i32, 4> = StackVec::from_slice(&[10, 30]);
    assert!(!v.is_spilled());
    v.insert(1, 20);
    v.insert(0, 5);
    assert!(!v.is_spilled());
    assert_eq!(v.as_slice(), &[5, 10, 20, 30]);

    assert_eq!(v.remove(0), 5);
    assert_eq!(v.as_slice(), &[10, 20, 30]);

    v.extend_from_slice(&[40, 50]);
    assert!(v.is_spilled());
    assert_eq!(v.as_slice(), &[10, 20, 30, 40, 50]);

    v.resize(7, 99);
    assert_eq!(v.as_slice(), &[10, 20, 30, 40, 50, 99, 99]);

    v.truncate(3);
    assert_eq!(v.as_slice(), &[10, 20, 30]);

    v.clear();
    assert!(v.is_empty());
}

#[test]
fn from_iter_and_into_iter_both_modes() {
    let inline: StackVec<u32, 4> = (1..=4).collect();
    assert!(!inline.is_spilled());
    let mut it = inline.into_iter();
    assert_eq!(it.len(), 4);
    assert_eq!(it.next(), Some(1));
    assert_eq!(it.next_back(), Some(4));
    assert_eq!(it.collect::<Vec<_>>(), vec![2, 3]);

    let heap: StackVec<u32, 4> = (1..=6).collect();
    assert!(heap.is_spilled());
    let rev: Vec<u32> = heap.into_iter().rev().collect();
    assert_eq!(rev, vec![6, 5, 4, 3, 2, 1]);
}

#[test]
fn with_capacity_respects_inline_bound() {
    let small: StackVec<u64, 8> = StackVec::with_capacity(8);
    assert!(!small.is_spilled());
    let large: StackVec<u64, 8> = StackVec::with_capacity(9);
    assert!(large.is_spilled());
}
