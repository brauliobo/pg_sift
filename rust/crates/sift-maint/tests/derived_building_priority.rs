//! Behavioral regression tests for Commit `6ebc12bf54`:
//! prioritizing `sift_preagg` / `sift_proj` `state=building` derived rebuilds
//! (`SIFT_REFRESH_BUILDING_FAST`) ahead of `sift_scope` (`SIFT_REFRESH_BUILDING_SCOPE`)
//! in `MaintScheduler` across ready heaps, delayed queues, multi-quantum `More`
//! continuations, `note_derived_building`, and `FAIR_EVERY=16` anti-starvation.

use std::sync::atomic::{AtomicI32, AtomicI64, Ordering};

use sift_maint::{
    EnqResult, FAIR_EVERY, MaintHost, MaintKind, MaintLive, MaintPhase, MaintReq, MaintScheduler,
    PacerTier, RefreshPolicy, SIFT_REFRESH_BUILDING_FAST, SIFT_REFRESH_BUILDING_SCOPE, StepOutcome,
    WorkerTicket,
};
use sift_shm::{LockToken, Oid};

#[derive(Debug)]
struct TestHost {
    now_us: AtomicI64,
    pid: AtomicI32,
}

impl TestHost {
    fn new(now_us: i64, pid: i32) -> Self {
        Self {
            now_us: AtomicI64::new(now_us),
            pid: AtomicI32::new(pid),
        }
    }

    fn advance(&self, delta: i64) -> i64 {
        self.now_us.fetch_add(delta, Ordering::AcqRel) + delta
    }
}

impl MaintHost for TestHost {
    fn now_us(&self) -> i64 {
        self.now_us.load(Ordering::Acquire)
    }

    fn self_pid(&self) -> i32 {
        self.pid.load(Ordering::Acquire)
    }

    fn pid_alive(&self, _pid: i32) -> bool {
        true
    }

    fn spawn_worker(&self, _db: Oid, _ticket: WorkerTicket) -> bool {
        true
    }
}

#[test]
fn building_preagg_prioritized_ahead_of_older_scope_in_hot_cold_and_delayed_queues() {
    let host = TestHost::new(1_000_000, 700);
    let mut tok = LockToken::root();

    // Test both hot (P1 default) and cold (P2 explicit, matching C default) buckets,
    // plus delayed queues (`derived_refresh_delay = 300ms`).
    for (tier_opt, delay_us) in [
        (None, 0i64),
        (Some(PacerTier::P2), 0i64),
        (Some(PacerTier::P2), 300_000i64),
    ] {
        let sched = MaintScheduler::with_capacity(64, 2, 100);
        sched.set_max_derived_workers(1, &mut tok);
        let not_before = if delay_us > 0 {
            host.now_us() + delay_us
        } else {
            0
        };

        // Enqueue facts_scope FIRST (lower OID = 100, oldest enqueued_at) so FIFO/OID order
        // would otherwise run it before the preagg indexes.
        let mut req_scope = MaintReq::new(1, 100, MaintKind::DerivedRefresh)
            .with_refresh_flags(SIFT_REFRESH_BUILDING_SCOPE);
        req_scope.tier = tier_opt;
        req_scope.not_before = not_before;
        assert_eq!(
            sched.enqueue(&host, &req_scope, &mut tok),
            EnqResult::Queued
        );

        host.advance(10);
        let mut req_pa_part = MaintReq::new(1, 200, MaintKind::DerivedRefresh)
            .with_refresh_flags(SIFT_REFRESH_BUILDING_FAST);
        req_pa_part.tier = tier_opt;
        req_pa_part.not_before = not_before;
        assert_eq!(
            sched.enqueue(&host, &req_pa_part, &mut tok),
            EnqResult::Queued
        );

        host.advance(10);
        let mut req_pa_gran = MaintReq::new(1, 300, MaintKind::DerivedRefresh)
            .with_refresh_flags(SIFT_REFRESH_BUILDING_FAST);
        req_pa_gran.tier = tier_opt;
        req_pa_gran.not_before = not_before;
        assert_eq!(
            sched.enqueue(&host, &req_pa_gran, &mut tok),
            EnqResult::Queued
        );

        if delay_us > 0 {
            assert!(sched.claim(&host, 0, true, false, &mut tok).is_none());
            host.advance(delay_us);
        }

        // Claim order MUST serve both preagg indexes (200, 300 in FIFO order) BEFORE scope (100)!
        let mut order = Vec::new();
        while let Some(c) = sched.claim(&host, 0, true, false, &mut tok) {
            // Report parallel aux_workers telemetry during building rebuilds.
            sched.progress(
                &c,
                if c.rel == 100 {
                    MaintPhase::ScopeRefresh
                } else {
                    MaintPhase::Preagg
                },
                MaintLive {
                    done: 3,
                    total: 6,
                    aux_workers: 2,
                    ..MaintLive::default()
                },
                &mut tok,
            );
            let rows = sched.snapshot_rows(host.now_us(), &tok);
            let active = rows.iter().find(|r| !r.queued && r.rel == c.rel);
            assert_eq!(active.map(|r| r.live.aux_workers), Some(2));

            order.push((c.rel, c.refresh_flags));
            assert!(sched.complete(&host, &c, StepOutcome::Done, &mut tok));
        }

        assert_eq!(
            order,
            vec![
                (200, SIFT_REFRESH_BUILDING_FAST),
                (300, SIFT_REFRESH_BUILDING_FAST),
                (100, SIFT_REFRESH_BUILDING_SCOPE),
            ]
        );
    }
}

#[test]
fn note_derived_building_promotes_queued_and_preserves_across_more_clears_on_rerun() {
    let sched = MaintScheduler::with_capacity(64, 2, 100);
    let host = TestHost::new(2_000_000, 701);
    let mut tok = LockToken::root();
    sched.set_max_derived_workers(1, &mut tok);

    // Enqueue scope (rel 10) first, normal derived (rel 20) second, preagg (rel 30) third,
    // initially without building flags.
    for rel in [10u32, 20, 30] {
        host.advance(10);
        let mut r = MaintReq::new(1, rel, MaintKind::DerivedRefresh);
        r.tier = Some(PacerTier::P2);
        assert_eq!(sched.enqueue(&host, &r, &mut tok), EnqResult::Queued);
    }

    // Mark rel 10 as building scope and rel 30 as building fast via `note_derived_building`.
    sched.note_derived_building(1, 10, true, &mut tok);
    sched.note_derived_building(1, 30, false, &mut tok);

    // Claim #1 must be rel 30 (rank +1 > rank 0 > rank -1).
    let Some(c1) = sched.claim(&host, 0, true, false, &mut tok) else {
        panic!("expected claim for building preagg rel 30");
    };
    assert_eq!(c1.rel, 30);
    assert_eq!(c1.refresh_flags, SIFT_REFRESH_BUILDING_FAST);

    // Complete rel 30 with `More`: its building flag MUST persist across quanta so it stays ahead!
    assert!(sched.complete(&host, &c1, StepOutcome::More, &mut tok));
    let Some(c1_q2) = sched.claim(&host, 0, true, false, &mut tok) else {
        panic!("expected second quantum claim for rel 30");
    };
    assert_eq!(c1_q2.rel, 30);
    assert_eq!(c1_q2.refresh_flags, SIFT_REFRESH_BUILDING_FAST);

    // Coalesce a fresh request while rel 30 is claimed (triggering rerun), then finish `Done`:
    // the rerun clears `refresh_flags` back to 0 so normal refreshes resume FIFO!
    let mut rerun_req = MaintReq::new(1, 30, MaintKind::DerivedRefresh);
    rerun_req.tier = Some(PacerTier::P2);
    assert_eq!(
        sched.enqueue(&host, &rerun_req, &mut tok),
        EnqResult::Coalesced
    );
    assert!(sched.complete(&host, &c1_q2, StepOutcome::Done, &mut tok));

    // Now rel 20 (rank 0, older) beats rel 30 (rank 0, newer rerun), and both beat rel 10 (rank -1)!
    let Some(c2) = sched.claim(&host, 0, true, false, &mut tok) else {
        panic!("expected claim for rel 20");
    };
    assert_eq!(c2.rel, 20);
    assert!(sched.complete(&host, &c2, StepOutcome::Done, &mut tok));

    let Some(c3) = sched.claim(&host, 0, true, false, &mut tok) else {
        panic!("expected claim for rerun rel 30");
    };
    assert_eq!(c3.rel, 30);
    assert_eq!(c3.refresh_flags, 0);
    assert!(sched.complete(&host, &c3, StepOutcome::Done, &mut tok));

    let Some(c4) = sched.claim(&host, 0, true, false, &mut tok) else {
        panic!("expected final claim for building scope rel 10");
    };
    assert_eq!(c4.rel, 10);
    assert_eq!(c4.refresh_flags, SIFT_REFRESH_BUILDING_SCOPE);
    assert!(sched.complete(&host, &c4, StepOutcome::Done, &mut tok));
}

#[test]
fn refresh_policy_merge_wake_and_fair_every_16_antistarvation_for_building_scope() {
    let p1 = RefreshPolicy {
        dirty: 50,
        trigger: 100.0,
        delay_ms: 500,
        base: 42,
        flags: SIFT_REFRESH_BUILDING_FAST,
    };
    let p2 = RefreshPolicy {
        dirty: 60,
        trigger: f64::MAX,
        delay_ms: 200,
        base: 0,
        flags: 0,
    };
    let merged = RefreshPolicy::merge(p1, p2);
    assert_eq!(merged.dirty, 110);
    assert_eq!(merged.flags, SIFT_REFRESH_BUILDING_FAST);
    assert_eq!(merged.base, 42);
    assert_eq!(merged.trigger, 100.0);
    assert_eq!(merged.delay_ms, 200);
    assert!(merged.is_ready());

    // Verify `derived_refresh_wake` wakes a delayed slot and preserves building flags,
    // and verify `FAIR_EVERY = 16` still eventually serves an oldest building scope.
    let sched = MaintScheduler::with_capacity(128, 4, 100);
    let host = TestHost::new(3_000_000, 702);
    let mut tok = LockToken::root();
    sched.set_max_derived_workers(1, &mut tok);

    let mut scope_req = MaintReq::new(1, 50, MaintKind::DerivedRefresh)
        .with_refresh_flags(SIFT_REFRESH_BUILDING_SCOPE);
    scope_req.tier = Some(PacerTier::P2);
    scope_req.not_before = host.now_us() + 60_000_000;
    assert_eq!(
        sched.enqueue(&host, &scope_req, &mut tok),
        EnqResult::Queued
    );
    // Wake backoff with `derived_refresh_wake`:
    let mut wake = MaintReq::derived_refresh_wake(1, 50, 99, SIFT_REFRESH_BUILDING_SCOPE);
    wake.tier = Some(PacerTier::P2);
    assert_eq!(sched.enqueue(&host, &wake, &mut tok), EnqResult::Upgraded);

    // Continuously enqueue newer building preagg jobs across claims 1..=FAIR_EVERY.
    // On claim #FAIR_EVERY (PickMode::Fair), the oldest building scope MUST be served!
    let mut scope_served_at = None;
    for step in 1..=FAIR_EVERY {
        host.advance(10);
        let mut fast = MaintReq::new(1, 1000 + step, MaintKind::DerivedRefresh)
            .with_refresh_flags(SIFT_REFRESH_BUILDING_FAST);
        fast.tier = Some(PacerTier::P2);
        assert_eq!(sched.enqueue(&host, &fast, &mut tok), EnqResult::Queued);

        let Some(c) = sched.claim(&host, 0, true, false, &mut tok) else {
            panic!("expected claim at step {step}");
        };
        if c.rel == 50 {
            scope_served_at = Some(step);
        }
        assert!(sched.complete(&host, &c, StepOutcome::Done, &mut tok));
    }
    assert_eq!(scope_served_at, Some(FAIR_EVERY));
}
