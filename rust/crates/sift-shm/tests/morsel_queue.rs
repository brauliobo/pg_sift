//! Claims of a morsel queue shared by concurrent participants.

use sift_shm::morsel::{LocalMorselQueue, Morsel, MorselLanePlan, MorselQueue};

fn claim_all(queue: MorselQueue<'_>, participants: u32) -> Vec<Morsel> {
    std::thread::scope(|s| {
        let workers: Vec<_> = (0..participants)
            .map(|pid| s.spawn(move || core::iter::from_fn(|| queue.claim(pid)).collect::<Vec<_>>()))
            .collect();
        workers.into_iter().flat_map(|w| w.join().unwrap()).collect()
    })
}

fn granules_of(claims: &[Morsel]) -> Vec<(u32, u32)> {
    let mut all: Vec<_> = claims.iter().flat_map(|m| (m.first..m.first + m.n).map(|g| (m.part, g))).collect();
    all.sort_unstable();
    all
}

#[test]
fn every_granule_is_claimed_once() {
    let granules = [10, 0, 33, 1, 7];
    let expected: Vec<_> = (0u32..).zip(granules).flat_map(|(p, n)| (0..n).map(move |g| (p, g))).collect();
    for work in [None, Some([500, 0, 3, 90, 1].as_slice())] {
        let local = LocalMorselQueue::<62>::default();
        let queue = local.queue();
        assert!(queue.init(&granules, work, 4));
        assert_eq!(granules_of(&claim_all(queue, 4)), expected);
        assert_eq!(queue.unclaimed().next(), None);
        assert_eq!(queue.claim(0), None);
    }
}

#[test]
fn ordered_queue_serves_the_list_in_order() {
    let local = LocalMorselQueue::<62>::default();
    let queue = local.queue();
    assert!(queue.init(&[5, 9], None, 3));
    queue.set_ordered();
    let starts: Vec<_> = core::iter::from_fn(|| queue.claim(2)).map(|m| queue.start_of(m.part) + m.first).collect();
    assert_eq!(starts.first(), Some(&0));
    assert!(starts.is_sorted());
}

#[test]
fn lanes_split_at_the_work_and_drain_empties_them() {
    let local = LocalMorselQueue::<62>::default();
    let queue = local.queue();
    assert!(queue.init(&[10, 10], None, 2));
    let mut plan = MorselLanePlan::new(2, 20, 400);
    plan.add(10, 100);
    plan.add(10, 300);
    let ends = plan.finish().to_vec();
    assert_eq!(ends.last(), Some(&20));
    assert!(ends[0] > 10);
    queue.set_lanes(&ends);
    assert_eq!(queue.drain(), 20);
    assert_eq!(queue.claim(0), None);
}

#[test]
fn queue_refuses_what_it_cannot_hold() {
    let local = LocalMorselQueue::<62>::default();
    let queue = local.queue();
    assert!(!queue.init(&[1], None, 0));
    assert!(!queue.init(&[u32::MAX, 1], None, 1));
    assert!(!queue.init(&[1; 62], None, 1));
    assert!(queue.init(&[1; 61], None, 1));
}
