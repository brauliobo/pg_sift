use sift_f2_compact::dict::{StringDict, merge_dicts};
use std::collections::BTreeSet;

fn dict(strings: &BTreeSet<Vec<u8>>) -> StringDict {
    let mut off = vec![0];
    let mut bytes = Vec::new();
    for s in strings {
        bytes.extend_from_slice(s);
        off.push(bytes.len() as u32);
    }
    StringDict::new(off, bytes).expect("sorted offsets")
}

fn random_sets(seed: &mut u64, nsources: usize) -> Vec<BTreeSet<Vec<u8>>> {
    let mut next = |n: u64| {
        *seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (*seed >> 33) % n
    };
    (0..nsources)
        .map(|_| (0..next(40)).map(|_| (0..next(4)).map(|_| b'a' + next(3) as u8).collect()).collect())
        .collect()
}

#[test]
fn a_merged_dictionary_is_the_sorted_union_and_maps_keep_every_string() {
    let mut seed = 7;
    for round in 0..500 {
        let sets = random_sets(&mut seed, round % 6);
        let inputs: Vec<StringDict> = sets.iter().map(dict).collect();
        let union: BTreeSet<Vec<u8>> = sets.iter().flatten().cloned().collect();
        let mut polls = 0;
        let (merged, maps) = merge_dicts(&inputs, || {
            polls += 1;
            Ok::<(), ()>(())
        })
        .expect("no poll fails");
        assert!(merged.iter().eq(union.iter().map(Vec::as_slice)));
        assert_eq!((merged.len(), maps.len()), (polls, inputs.len()));
        for (input, map) in inputs.iter().zip(&maps) {
            assert_eq!(input.len(), map.codes.len());
            assert!(input.iter().zip(&map.codes).all(|(s, &code)| merged.get(code as usize) == Some(s)));
            assert_eq!(map.identity, map.codes.iter().enumerate().all(|(i, &code)| i == code as usize));
        }
    }
}

#[test]
fn a_failed_poll_ends_the_merge() {
    let input = dict(&[b"a".to_vec(), b"b".to_vec(), b"c".to_vec()].into());
    let mut left = 2;
    let stop = || {
        left -= 1;
        if left == 0 { Err("cancelled") } else { Ok(()) }
    };
    assert_eq!(merge_dicts(&[input], stop).unwrap_err(), "cancelled");
}

#[test]
fn offsets_outside_the_bytes_are_refused() {
    assert!(StringDict::new(vec![0, 4], b"abc".to_vec()).is_none());
    assert!(StringDict::new(vec![2, 1], b"abc".to_vec()).is_none());
    assert!(StringDict::new(vec![], vec![]).is_none());
}
