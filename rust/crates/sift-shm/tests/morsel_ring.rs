//! Unit tests for `sift_shm::morsel_test_ops` and `sift_shm::ring_test_ops`.

use sift_shm::morsel_test::check_lane_runs;
use sift_shm::morsel_test::fill_zipf_part_sizes;
use sift_shm::morsel_test::flat_start;
use sift_shm::morsel_test::lane_left;
use sift_shm::morsel_test::lane_work_sum;
use sift_shm::morsel_test::{ClaimOkArgs, claim_ok};
use sift_shm::ring_test::RING_SITES_MAX;
use sift_shm::ring_test::RingSiteTracker;
use sift_shm::ring_test::ring_walk_params_valid;
use sift_shm::ring_test::ring_walk_verify;

#[test]
fn morsel_test_ops_zipf_and_selftest() {
    let mut parts = [0u32; 8];
    fill_zipf_part_sizes(&mut parts, 100, 3);
    assert_eq!(parts.iter().sum::<u32>(), 100);
    assert_eq!(flat_start(&[10, 20, 30], 2), 30);
    assert!(lane_left(100, 4, 0) > 0);
    assert_eq!(lane_left(10, 0, 0), 0);
    assert!(claim_ok(ClaimOkArgs {
        sizes: &[10, 20],
        total: 30,
        participants: 2,
        weighted: true,
        part: 0,
        first: 2,
        n: 3,
        flat: 2
    }));
    assert!(!claim_ok(ClaimOkArgs {
        sizes: &[10, 20],
        total: 30,
        participants: 2,
        weighted: true,
        part: 0,
        first: 8,
        n: 5,
        flat: 8
    }));
    assert_eq!(check_lane_runs(), Ok(()));
    assert_eq!(lane_work_sum(&[0, 10], &[10, 20], &[100, 200], 5, 15), 100);
}

#[test]
fn ring_test_ops_tracking_and_wraparound_walk() {
    let mut tr = RingSiteTracker::new();
    tr.note("a", u32::MAX - 1).unwrap();
    tr.note("a", u32::MAX).unwrap();
    tr.note("a", 0).unwrap();
    assert_eq!(tr.len(), 1);
    let ent = tr.get(0).unwrap();
    assert_eq!(ent.takes, 3);
    assert_eq!(ent.wraps, 1);

    tr.clear();
    assert!(tr.is_empty());
    assert!(ring_walk_params_valid(64, 128));
    assert!(!ring_walk_params_valid(63, 128));
    assert!(ring_walk_verify(64, 256, &mut tr).unwrap());
    let walk = tr.get(0).unwrap();
    assert_eq!(walk.site, "walk");
    assert_eq!(walk.takes, 512);
    assert_eq!(walk.wraps, 1);

    let mut full = RingSiteTracker::new();
    for i in 0..RING_SITES_MAX {
        full.note(&format!("s{i}"), i as u32).unwrap();
    }
    assert!(full.note("overflow", 0).is_err());
}
