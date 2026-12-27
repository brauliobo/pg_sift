use core::cmp::Ordering;
use sift_host::sort::{sort_by, sort_by_key, sort_unstable_by, sort_unstable_by_key};

#[test]
fn edge_cases_empty_single_and_two() {
    let mut empty: [i32; 0] = [];
    sort_by(&mut empty, &mut |a, b| a.cmp(b));
    sort_unstable_by(&mut empty, &mut |a, b| a.cmp(b));

    let mut one = [42];
    sort_by(&mut one, &mut |a, b| a.cmp(b));
    assert_eq!(one, [42]);
    sort_unstable_by(&mut one, &mut |a, b| a.cmp(b));
    assert_eq!(one, [42]);

    let mut two = [9, 3];
    sort_by(&mut two, &mut |a, b| a.cmp(b));
    assert_eq!(two, [3, 9]);
    sort_unstable_by(&mut two, &mut |a, b| b.cmp(a));
    assert_eq!(two, [9, 3]);
}

#[test]
fn stability_stack_and_heap_paths() {
    for n in [0usize, 1, 7, 32, 33, 250] {
        let mut items: Vec<(u32, usize)> =
            (0..n).map(|i| (((i * 37 + 13) % 7) as u32, i)).collect();
        let mut expected = items.clone();
        expected.sort_by(|a, b| a.0.cmp(&b.0));

        sort_by(&mut items, &mut |a, b| a.0.cmp(&b.0));
        assert_eq!(items, expected, "mismatch for n={n}");
    }
}

#[test]
fn unstable_sort_stack_and_heap_paths() {
    for n in [0usize, 1, 15, 32, 33, 400] {
        let mut items: Vec<i64> = (0..n)
            .map(|i| ((i as i64).wrapping_mul(1_103_515_245) + 12_345) % 97)
            .collect();
        let mut expected = items.clone();
        expected.sort_unstable_by(|a, b| b.cmp(a));

        sort_unstable_by(&mut items, &mut |a, b| b.cmp(a));
        assert_eq!(items, expected, "mismatch for n={n}");
    }
}

#[test]
fn non_copy_and_zst_elements() {
    let mut strings: Vec<String> = ["delta", "alpha", "charlie", "bravo", "alpha"]
        .into_iter()
        .map(String::from)
        .collect();
    sort_by(&mut strings, &mut |a, b| a.cmp(b));
    assert_eq!(strings, ["alpha", "alpha", "bravo", "charlie", "delta"]);

    let mut zsts = [(); 40];
    sort_by(&mut zsts, &mut |_, _| Ordering::Equal);
    sort_unstable_by(&mut zsts, &mut |_, _| Ordering::Equal);
}

#[test]
fn key_helpers_match_std() {
    let mut a: Vec<(i32, usize)> = (0..50).map(|i| ((i * 19 % 11) as i32, i)).collect();
    let mut expected = a.clone();
    expected.sort_by_key(|&(k, _)| k);
    sort_by_key(&mut a, |&(k, _)| k);
    assert_eq!(a, expected);

    let mut b: Vec<i32> = (0..50).map(|i| (i * 23 + 7) % 17).collect();
    let mut expected_b = b.clone();
    expected_b.sort_unstable_by_key(|&x| -x);
    sort_unstable_by_key(&mut b, |&x| -x);
    assert_eq!(b, expected_b);
}
