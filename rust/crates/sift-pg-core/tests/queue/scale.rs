use crate::server::Queue;
use sift_host::pg_consts::{SIFT_MK_COMPACT_PART, SIFT_MK_SLAB_FLUSH, SIFT_MSTEP_DONE};
use sift_maint::maint_shm_consts::{SIFT_ENQ_EVICTED, SIFT_ENQ_QUEUED};
use sift_maint::sched::request::TIER_P0;
use sift_maint::shm_defer::SIFT_MK_TAIL_SHRINK;
use sift_maint::types::MAINT_SLOTS;
use std::time::{Duration, Instant};

const FULL: u32 = MAINT_SLOTS as u32;

fn assert_fast(what: &str, f: impl FnOnce()) {
    let started = Instant::now();
    f();
    assert!(started.elapsed() < Duration::from_millis(500), "{what} took {:?}", started.elapsed());
}

#[test]
fn a_full_queue_is_served_without_a_look_at_every_slot() {
    let q = Queue::new(16);
    for i in 0..FULL - 2 {
        assert_eq!(q.enq(5, 100 + i, SIFT_MK_TAIL_SHRINK), SIFT_ENQ_QUEUED);
    }
    assert_eq!(q.enq(5, 900_001, SIFT_MK_COMPACT_PART), SIFT_ENQ_QUEUED);
    assert_eq!(q.enq(5, 900_002, SIFT_MK_SLAB_FLUSH), SIFT_ENQ_QUEUED);
    assert_eq!(q.shared.read().nqueued, FULL);

    let (urgent, seen) = q.counted_claim(5);
    assert_eq!((urgent.rel, urgent.tier), (900_002, TIER_P0));
    assert!((1..=64).contains(&seen), "the urgent claim looked at {seen} slots");
    q.end(&urgent, SIFT_MSTEP_DONE);
    let (oldest, seen) = q.counted_claim(5);
    assert_eq!(oldest.rel, 100);
    assert!((1..=64).contains(&seen), "the oldest claim looked at {seen} slots");
    q.end(&oldest, SIFT_MSTEP_DONE);

    for i in 0..2 {
        assert_eq!(q.enq(5, 910_000 + i, SIFT_MK_TAIL_SHRINK), SIFT_ENQ_QUEUED);
    }
    assert_fast("256 evictions", || {
        for i in 0..256 {
            assert_eq!(q.enq(5, 920_000 + i, SIFT_MK_COMPACT_PART), SIFT_ENQ_EVICTED);
        }
    });
    assert_fast("256 purges", || (0..256).for_each(|i| q.table().purge_rel(5, 920_000 + i, None)));
    assert_eq!(q.shared.read().nqueued, FULL - 256);
    let (fair, seen) = q.counted_claim(5);
    assert!((1..=128).contains(&seen), "the fair claim looked at {seen} slots");
    q.end(&fair, SIFT_MSTEP_DONE);
}

#[test]
fn a_small_database_does_not_wait_for_a_noisy_one() {
    let q = Queue::new(8);
    for i in 0..32_768 {
        assert_eq!(q.enq(6, 100 + i, SIFT_MK_COMPACT_PART), SIFT_ENQ_QUEUED);
    }
    assert_eq!(q.enq(5, 77, SIFT_MK_TAIL_SHRINK), SIFT_ENQ_QUEUED);
    let (claim, seen) = q.counted_claim(5);
    assert_eq!((claim.db, claim.rel), (5, 77));
    assert!((1..=128).contains(&seen), "the claim looked at {seen} slots");
}
