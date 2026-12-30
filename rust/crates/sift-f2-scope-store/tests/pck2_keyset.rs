use sift_f2_scope_store::pck2_keyset::{
    KeyMemberSet, PCK2_KEY_INDEX_MAX_MEMBERS, PCK2_KEY_INDEX_MAX_SPAN,
};

#[test]
fn empty_and_single_variants() {
    let empty = KeyMemberSet::from_sorted_members(&[]);
    assert!(matches!(empty, KeyMemberSet::Empty));
    assert_eq!(empty.byte_size(), 0);
    let mut keep = [true, true, true];
    empty.probe_slice(&[1, 2, 3], &mut keep);
    assert_eq!(keep, [false, false, false]);

    let single = KeyMemberSet::from_sorted_members(&[42]);
    assert!(matches!(single, KeyMemberSet::Single(42)));
    assert_eq!(single.byte_size(), 0);
    single.probe_slice(&[41, 42, 43], &mut keep);
    assert_eq!(keep, [false, true, false]);
}

#[test]
fn bitset_variant_handles_negative_and_boundary_members() {
    let members = [-100i64, -1, 0, 63, 64, 127, 128];
    let set = KeyMemberSet::from_sorted_members(&members);
    assert!(matches!(set, KeyMemberSet::Bitset { .. }));
    assert!(set.byte_size() > 0);

    let probes = [-101, -100, -50, -1, 0, 63, 64, 65, 128, 129];
    let mut keep = vec![false; probes.len()];
    set.probe_slice(&probes, &mut keep);
    assert_eq!(
        keep,
        vec![
            false, true, false, true, true, true, true, false, true, false
        ]
    );
}

#[test]
fn hash32_variant_handles_u32_max_sentinel() {
    let members = [10i64, 100_000, i64::from(u32::MAX)];
    let set = KeyMemberSet::from_sorted_members(&members);
    assert!(matches!(
        set,
        KeyMemberSet::Hash32 {
            has_sentinel: true,
            ..
        }
    ));
    assert!(set.byte_size() > 0);

    let probes = [
        -1,
        0,
        10,
        100_000,
        i64::from(u32::MAX),
        i64::from(u32::MAX) + 1,
    ];
    let mut keep = vec![false; probes.len()];
    set.probe_slice(&probes, &mut keep);
    assert_eq!(keep, vec![false, false, true, true, true, false]);
}

#[test]
fn hash64_variant_handles_negative_and_u64_max_sentinel() {
    let members = [i64::MIN, -1i64, 0, 1i64 << 40, i64::MAX];
    let set = KeyMemberSet::from_sorted_members(&members);
    assert!(matches!(
        set,
        KeyMemberSet::Hash64 {
            has_sentinel: true,
            ..
        }
    ));
    assert!(set.byte_size() > 0);

    let probes = [i64::MIN, -2, -1, 0, 1, 1i64 << 40, i64::MAX];
    let mut keep = vec![false; probes.len()];
    set.probe_slice(&probes, &mut keep);
    assert_eq!(keep, vec![true, false, true, true, false, true, true]);
}

#[test]
fn too_large_and_interrupt_propagation() {
    // Exceeds both PCK2_KEY_INDEX_MAX_MEMBERS and PCK2_KEY_INDEX_MAX_SPAN.
    let mut big = Vec::with_capacity(PCK2_KEY_INDEX_MAX_MEMBERS + 1);
    for i in 0..=PCK2_KEY_INDEX_MAX_MEMBERS {
        big.push(i as i64);
    }
    *big.last_mut().unwrap() = (PCK2_KEY_INDEX_MAX_SPAN as i64) + 100;
    let set = KeyMemberSet::from_sorted_members(&big);
    assert!(matches!(set, KeyMemberSet::TooLarge));
    assert_eq!(set.byte_size(), 0);

    let single = KeyMemberSet::from_sorted_members(&[7]);
    let probes = vec![7i64; 5000];
    let mut keep = vec![false; 5000];
    let mut calls = 0usize;
    let err = single.probe_slice_with(&probes, &mut keep, || {
        calls += 1;
        if calls == 2 {
            Err("interrupted")
        } else {
            Ok(())
        }
    });
    assert_eq!(err, Err("interrupted"));
    assert_eq!(calls, 2);
}
