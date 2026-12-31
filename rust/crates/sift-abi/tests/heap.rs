use sift_abi::heap::{heapify, sift_down, sift_up, sort_heap, try_sift_down};

fn mix(seed: &mut u64) -> u64 {
    *seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
    *seed >> 33
}

fn is_heap(heap: &[u64]) -> bool {
    (1..heap.len()).all(|at| heap[(at - 1) / 2] <= heap[at])
}

#[test]
fn heaps_of_every_size_stay_ordered() {
    let mut seed = 7;
    for len in 0..70 {
        let values: Vec<u64> = (0..len).map(|_| mix(&mut seed) % 40).collect();
        let mut sorted = values.clone();
        sorted.sort_unstable();

        let mut built = values.clone();
        heapify(&mut built, u64::lt);
        assert!(is_heap(&built));

        let mut pushed = Vec::new();
        for value in values {
            pushed.push(value);
            sift_up(&mut pushed, u64::lt);
            assert!(is_heap(&pushed));
        }

        let mut popped = Vec::new();
        while !pushed.is_empty() {
            popped.push(pushed.swap_remove(0));
            sift_down(&mut pushed, 0, u64::lt);
            assert!(is_heap(&pushed));
        }
        assert_eq!(popped, sorted);

        sort_heap(&mut built, u64::lt);
        built.reverse();
        assert_eq!(built, sorted);
    }
}

#[test]
fn equal_entries_stay_where_they_are() {
    let mut heap = [(1, 'a'), (1, 'b'), (1, 'c')];
    heapify(&mut heap, |a, b| a.0 < b.0);
    sift_up(&mut heap, |a, b| a.0 < b.0);
    assert_eq!(heap, [(1, 'a'), (1, 'b'), (1, 'c')]);
}

#[test]
fn a_failed_comparison_keeps_every_entry() {
    let mut heap = [9, 1, 2, 3, 4, 5, 6];
    let mut left = 3;
    let failed = try_sift_down(&mut heap, 0, |a, b| {
        left -= 1;
        if left == 0 { Err("stop") } else { Ok(a < b) }
    });
    assert_eq!(failed, Err("stop"));
    heap.sort_unstable();
    assert_eq!(heap, [1, 2, 3, 4, 5, 6, 9]);
}
