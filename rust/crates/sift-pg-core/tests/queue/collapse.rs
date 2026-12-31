use crate::server::{Queue, req};
use sift_host::pg_consts::{
    SIFT_MK_COMPACT_PART, SIFT_MK_QUARANTINE_MARK, SIFT_MK_SLAB_FLUSH, SIFT_MSTEP_BUSY, SIFT_MSTEP_DEFERRED,
    SIFT_MSTEP_DONE, SIFT_MSTEP_FAILED, SIFT_MSTEP_MORE,
};
use sift_maint::maint_shm_consts::{SIFT_ENQ_COALESCED, SIFT_ENQ_EVICTED, SIFT_ENQ_FULL, SIFT_ENQ_QUEUED};
use sift_maint::sched::request::retry_backoff_us;
use sift_maint::shm_defer::{
    SIFT_MAINT_BUSY_US, SIFT_MAINT_COALESCE_OCCUPANCY as CROWDED, SIFT_MAINT_DEFER_US, SIFT_MAINT_REFUSED,
    SIFT_MK_PEND_DEL_FOLD, SIFT_MK_TAIL_SHRINK,
};
use sift_maint::types::MAINT_SLOTS;

const DRAINS: [u32; 2] = [SIFT_MK_SLAB_FLUSH, SIFT_MK_PEND_DEL_FOLD];

fn assert_wakes_at(q: &Queue, due: i64, what: &str) {
    q.server.now.set(due - 1);
    assert!(!q.table().has_work(5, true), "{what} may run early");
    q.server.now.set(due);
}

fn enqueue_part(q: &Queue, kind: u32, part_id: u64) -> u32 {
    let mut r = req(5, 1, kind);
    r.part_id = part_id;
    q.table().enqueue(&r)
}

#[test]
fn a_crowded_queue_joins_partitions_and_keeps_their_backoff() {
    for kind in DRAINS {
        for (outcome, retry) in [(SIFT_MSTEP_FAILED, false), (SIFT_MSTEP_BUSY, false), (SIFT_MSTEP_BUSY, true)] {
            let q = Queue::new(4);
            let failures = u32::from(retry || outcome == SIFT_MSTEP_FAILED);
            assert_eq!(enqueue_part(&q, kind, 1), SIFT_ENQ_QUEUED);
            let mut claim = q.must_claim(5);
            assert_eq!(claim.part_id, 1);
            if retry {
                q.end(&claim, SIFT_MSTEP_FAILED);
                q.server.now.set(q.slot(&claim).not_before);
                claim = q.must_claim(5);
            }
            q.end(&claim, outcome);
            let due = q.slot(&claim).not_before;
            assert!(due > q.server.now.get());
            assert_eq!(q.slot(&claim).failures, failures);
            assert_eq!(enqueue_part(&q, kind, 2), SIFT_ENQ_QUEUED);
            (1..CROWDED - 1).for_each(|rel| assert_eq!(q.enq(7, rel, SIFT_MK_COMPACT_PART), SIFT_ENQ_QUEUED));
            assert_eq!(q.counts(), (CROWDED, 2, 0));
            assert_eq!(q.enq(7, CROWDED, SIFT_MK_COMPACT_PART), SIFT_ENQ_QUEUED);
            assert_eq!(q.counts(), (CROWDED, 0, 0));
            assert_eq!(enqueue_part(&q, kind, 0), SIFT_ENQ_COALESCED);
            let what = format!("kind {kind} joined after outcome {outcome}");
            assert_wakes_at(&q, due, &what);
            let claim = q.must_claim(5);
            assert_eq!((claim.part_id, claim.failures), (0, failures), "{what}");
        }
    }
}

/// Fills the queue so far that the queued partition joins the claimed request for the whole relation.
fn join_onto_claim(q: &Queue) {
    (1..CROWDED - 1).for_each(|rel| assert_eq!(q.enq(7, rel, SIFT_MK_COMPACT_PART), SIFT_ENQ_QUEUED));
    assert_eq!(q.counts().1, 1);
    assert_eq!(q.enq(7, CROWDED, SIFT_MK_COMPACT_PART), SIFT_ENQ_QUEUED);
    assert_eq!((q.counts().1, q.counts().2), (0, 1));
}

struct Joined {
    part_outcome: u32,
    outcome: u32,
    naptime_ms: u32,
    delay: i64,
    failures: u32,
    /// Failures of the request for the whole relation before.
    prior: u32,
}

const fn joined(outcomes: (u32, u32), naptime_ms: u32, delay: i64, failures: u32, prior: u32) -> Joined {
    Joined { part_outcome: outcomes.0, outcome: outcomes.1, naptime_ms, delay, failures, prior }
}

const JOINED: [Joined; 7] = [
    joined((SIFT_MSTEP_FAILED, SIFT_MSTEP_BUSY), 1000, 2_000_000, 1, 0),
    joined((SIFT_MSTEP_BUSY, SIFT_MSTEP_FAILED), 200, SIFT_MAINT_BUSY_US, 1, 0),
    joined((SIFT_MSTEP_FAILED, SIFT_MSTEP_FAILED), 1000, 4_000_000, 2, 0),
    joined((SIFT_MSTEP_FAILED, SIFT_MSTEP_DONE), 1000, 2_000_000, 1, 0),
    joined((SIFT_MSTEP_FAILED, SIFT_MSTEP_MORE), 1000, 2_000_000, 1, 0),
    joined((SIFT_MSTEP_FAILED, SIFT_MSTEP_DONE), 1000, 2_000_000, 1, 3),
    joined((SIFT_MSTEP_FAILED, SIFT_MSTEP_MORE), 1000, 2_000_000, 1, 3),
];

#[test]
fn a_partition_that_joins_a_running_request_keeps_its_backoff() {
    for kind in DRAINS {
        for case in &JOINED {
            let what =
                format!("kind {kind}, outcomes {} and {}, prior {}", case.part_outcome, case.outcome, case.prior);
            let q = Queue::new(4);
            q.set_limits(4, case.naptime_ms);
            let due = q.server.now.get() + case.delay;
            assert_eq!(enqueue_part(&q, kind, 1), SIFT_ENQ_QUEUED);
            let part = q.must_claim(5);
            assert_eq!(part.part_id, 1);
            q.end(&part, case.part_outcome);
            assert_eq!(enqueue_part(&q, kind, 0), SIFT_ENQ_QUEUED);
            let naptime_ms = if case.prior > 0 { 100 } else { case.naptime_ms };
            q.set_limits(4, naptime_ms);
            for attempt in 1..=case.prior {
                let whole = q.must_claim(5);
                assert_eq!(whole.part_id, 0);
                q.end(&whole, SIFT_MSTEP_FAILED);
                q.wait(retry_backoff_us(kind, attempt, naptime_ms));
            }
            let whole = q.must_claim(5);
            assert_eq!((whole.part_id, whole.failures), (0, case.prior));
            join_onto_claim(&q);
            q.end(&whole, case.outcome);
            assert_wakes_at(&q, due, &what);
            let next = q.must_claim(5);
            assert_eq!((next.part_id, next.failures), (0, case.failures), "{what}");
            q.end(&next, SIFT_MSTEP_FAILED);
            q.wait(retry_backoff_us(kind, case.failures + 1, naptime_ms));
            assert_eq!(q.slot(&next).not_before, q.server.now.get(), "{what}");
            let last = q.must_claim(5);
            q.end(&last, SIFT_MSTEP_MORE);
            assert_eq!(q.must_claim(5).failures, 0);
        }
    }
}

#[test]
fn a_partition_that_joins_the_request_of_a_lost_worker_keeps_its_backoff() {
    for kind in DRAINS {
        for (what, failed, reaped) in [("termination", false, false), ("error", true, false), ("reap", true, true)] {
            let q = Queue::new(4);
            q.set_limits(4, 200);
            let due = q.server.now.get() + SIFT_MAINT_DEFER_US;
            assert_eq!(enqueue_part(&q, kind, 1), SIFT_ENQ_QUEUED);
            q.end(&q.must_claim(5), SIFT_MSTEP_DEFERRED);
            assert_eq!(enqueue_part(&q, kind, 0), SIFT_ENQ_QUEUED);
            assert_eq!(q.must_claim(5).part_id, 0);
            join_onto_claim(&q);
            q.server.all_dead.set(reaped);
            let reclaimed = if reaped { q.table().reap() } else { q.table().release_pid(crate::server::PID, failed) };
            assert_eq!(reclaimed, 1, "{what}");
            assert_wakes_at(&q, due, what);
            let claim = q.must_claim(5);
            assert_eq!((claim.part_id, claim.failures), (0, u32::from(failed)), "{what}");
        }
    }
}

#[test]
fn a_full_queue_never_loses_a_quarantine() {
    const FULL: u32 = MAINT_SLOTS as u32;
    let q = Queue::new(4);
    (1..=FULL).for_each(|rel| assert_eq!(q.enq(7, rel, SIFT_MK_COMPACT_PART), SIFT_ENQ_QUEUED));
    assert_eq!(q.enq(7, 70_001, SIFT_MK_QUARANTINE_MARK), SIFT_ENQ_EVICTED);
    assert!(q.shared.read().rescan_needed);
    for rel in 70_002..70_001 + FULL {
        assert_eq!(q.enq(7, rel, SIFT_MK_QUARANTINE_MARK), SIFT_ENQ_EVICTED);
    }
    for rel in 0..SIFT_MAINT_REFUSED as u32 {
        assert_eq!(q.enq(7, 200_001 + rel, SIFT_MK_QUARANTINE_MARK), SIFT_ENQ_FULL);
    }
    (300_001..=300_020).for_each(|rel| assert_eq!(q.enq(7, rel, SIFT_MK_TAIL_SHRINK), SIFT_ENQ_FULL));
    assert_eq!(q.shared.read().nrefused as usize, SIFT_MAINT_REFUSED);
    assert!(q.shared.read().refused.iter().all(|r| u32::from(r.kind) == SIFT_MK_QUARANTINE_MARK));
    assert_eq!(q.enq(7, 400_001, SIFT_MK_SLAB_FLUSH), SIFT_ENQ_FULL);
    let claim = q.must_claim(7);
    assert_eq!(claim.kind, SIFT_MK_QUARANTINE_MARK);
    q.end(&claim, SIFT_MSTEP_DONE);
    assert_eq!(q.shared.read().nrefused as usize, SIFT_MAINT_REFUSED - 1);
}
