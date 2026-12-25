//! Behavioral tests for `MaintScheduler`: 4-tier priority ordering, `FAIR_EVERY=16`
//! anti-starvation, coalescing/upgrade/rerun, occupancy collapse, eviction/refused ring,
//! fast/heavy worker pools, multi-DB kick, dead-PID & lapsed-lease reaping, and `TailCursor`.

use std::collections::HashSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI32, AtomicI64, Ordering};

use sift_maint::{
    CleanStamp, EnqResult, FAIR_EVERY, MAINT_LEASE_US, MaintCursor, MaintHost, MaintKind,
    MaintLive, MaintPhase, MaintReq, MaintScheduler, PacerTier, SkipReason, StepOutcome,
    TailCursor, WorkerTicket, fast_reserve,
};
use sift_shm::{LockToken, Oid};

#[derive(Debug)]
struct FakeHost {
    now_us: AtomicI64,
    pid: AtomicI32,
    alive_pids: Mutex<HashSet<i32>>,
    deferred_dbs: Mutex<HashSet<Oid>>,
    spawned: Mutex<Vec<(Oid, WorkerTicket)>>,
    starved: Mutex<Vec<(PacerTier, Oid)>>,
}

impl FakeHost {
    fn new(now_us: i64, pid: i32) -> Self {
        let mut alive = HashSet::new();
        alive.insert(pid);
        Self {
            now_us: AtomicI64::new(now_us),
            pid: AtomicI32::new(pid),
            alive_pids: Mutex::new(alive),
            deferred_dbs: Mutex::new(HashSet::new()),
            spawned: Mutex::new(Vec::new()),
            starved: Mutex::new(Vec::new()),
        }
    }

    fn set_now(&self, ts: i64) {
        self.now_us.store(ts, Ordering::Release);
    }

    fn advance(&self, delta: i64) -> i64 {
        self.now_us.fetch_add(delta, Ordering::AcqRel) + delta
    }

    fn set_pid(&self, pid: i32) {
        self.pid.store(pid, Ordering::Release);
        if let Ok(mut g) = self.alive_pids.lock() {
            g.insert(pid);
        }
    }

    fn kill_pid(&self, pid: i32) {
        if let Ok(mut g) = self.alive_pids.lock() {
            g.remove(&pid);
        }
    }

    fn set_defer_cold(&self, db: Oid, defer: bool) {
        if let Ok(mut g) = self.deferred_dbs.lock() {
            if defer {
                g.insert(db);
            } else {
                g.remove(&db);
            }
        }
    }
}

impl MaintHost for FakeHost {
    fn now_us(&self) -> i64 {
        self.now_us.load(Ordering::Acquire)
    }

    fn self_pid(&self) -> i32 {
        self.pid.load(Ordering::Acquire)
    }

    fn pid_alive(&self, pid: i32) -> bool {
        self.alive_pids.lock().is_ok_and(|g| g.contains(&pid))
    }

    fn spawn_worker(&self, db: Oid, ticket: WorkerTicket) -> bool {
        if let Ok(mut g) = self.spawned.lock() {
            g.push((db, ticket));
        }
        true
    }

    fn defer_cold(&self, db: Oid) -> bool {
        self.deferred_dbs.lock().is_ok_and(|g| g.contains(&db))
    }

    fn note_starved(&self, tier: PacerTier, db: Oid, _now_us: i64) {
        if let Ok(mut g) = self.starved.lock() {
            g.push((tier, db));
        }
    }
}

#[test]
fn four_tier_priority_ordering_and_fair_every_16_anti_starvation() {
    let sched = MaintScheduler::with_capacity(256, 8, 1_000);
    let host = FakeHost::new(1_000_000, 100);
    let mut tok = LockToken::root();

    // Enqueue oldest P3 job first at t = 1_000_000.
    assert_eq!(
        sched.enqueue(
            &host,
            &MaintReq::new(1, 900, MaintKind::TailShrink),
            &mut tok
        ),
        EnqResult::Queued
    );

    // Enqueue P2, P1, P0, and QuarantineMark (P0 20000+) at later timestamps.
    host.advance(10);
    assert_eq!(
        sched.enqueue(
            &host,
            &MaintReq::new(1, 800, MaintKind::CompactPart),
            &mut tok
        ),
        EnqResult::Queued
    );
    host.advance(10);
    assert_eq!(
        sched.enqueue(
            &host,
            &MaintReq::new(1, 700, MaintKind::Bm25Merge),
            &mut tok
        ),
        EnqResult::Queued
    );
    host.advance(10);
    assert_eq!(
        sched.enqueue(
            &host,
            &MaintReq::new(1, 600, MaintKind::SlabFlush),
            &mut tok
        ),
        EnqResult::Queued
    );
    host.advance(10);
    assert_eq!(
        sched.enqueue(
            &host,
            &MaintReq::new(1, 500, MaintKind::QuarantineMark),
            &mut tok
        ),
        EnqResult::Queued
    );

    // Claim #1 must be QuarantineMark (score >= 20000), #2 must be SlabFlush (P0).
    let Some(c1) = sched.claim(&host, 0, true, false, &mut tok) else {
        panic!("expected QuarantineMark claim");
    };
    assert_eq!(c1.kind, MaintKind::QuarantineMark);
    assert!(sched.complete(&host, &c1, StepOutcome::Done, &mut tok));

    let Some(c2) = sched.claim(&host, 0, true, false, &mut tok) else {
        panic!("expected SlabFlush claim");
    };
    assert_eq!(c2.kind, MaintKind::SlabFlush);
    assert!(sched.complete(&host, &c2, StepOutcome::Done, &mut tok));

    // Flood a steady stream of P0 SlabFlush jobs for claims 3..=16.
    // On claim #16 (`FAIR_EVERY = 16`), PickMode::Fair MUST pick the oldest P3 TailShrink (rel 900)!
    let mut picked_p3_on_claim = None;
    for step in 3..=FAIR_EVERY {
        host.advance(10);
        let req = MaintReq::new(1, 1000 + step, MaintKind::SlabFlush);
        assert_eq!(sched.enqueue(&host, &req, &mut tok), EnqResult::Queued);
        let Some(c) = sched.claim(&host, 0, true, false, &mut tok) else {
            panic!("expected claim #{step}");
        };
        if c.rel == 900 && c.tier == PacerTier::P3 {
            picked_p3_on_claim = Some(step);
        }
        assert!(sched.complete(&host, &c, StepOutcome::Done, &mut tok));
    }
    assert_eq!(
        picked_p3_on_claim,
        Some(FAIR_EVERY),
        "expected FAIR_EVERY={FAIR_EVERY} anti-starvation claim to serve oldest P3 slot"
    );
}

#[test]
fn coalesce_upgrade_rerun_eviction_and_refused_ring() {
    // Tiny 4-slot scheduler to exercise eviction and refused ring deterministically.
    let sched = MaintScheduler::with_capacity(4, 4, 1_000);
    let host = FakeHost::new(10_000, 101);
    let mut tok = LockToken::root();

    // Enqueue P3 job, then upgrade same key to P1 -> coalesced/upgraded.
    let mut r_low = MaintReq::new(1, 10, MaintKind::TailShrink);
    assert_eq!(sched.enqueue(&host, &r_low, &mut tok), EnqResult::Queued);
    r_low.tier = Some(PacerTier::P1);
    assert_eq!(sched.enqueue(&host, &r_low, &mut tok), EnqResult::Upgraded);

    // Fill remaining 3 slots with P2/P3 jobs.
    assert_eq!(
        sched.enqueue(
            &host,
            &MaintReq::new(1, 20, MaintKind::TailShrink),
            &mut tok
        ),
        EnqResult::Queued
    );
    assert_eq!(
        sched.enqueue(
            &host,
            &MaintReq::new(1, 30, MaintKind::CompactPart),
            &mut tok
        ),
        EnqResult::Queued
    );
    assert_eq!(
        sched.enqueue(
            &host,
            &MaintReq::new(1, 40, MaintKind::CompactPart),
            &mut tok
        ),
        EnqResult::Queued
    );

    // Queue is full (4/4): P0 QuarantineMark evicts the lowest-score P3 job (rel 20).
    assert_eq!(
        sched.enqueue(
            &host,
            &MaintReq::new(1, 50, MaintKind::QuarantineMark),
            &mut tok
        ),
        EnqResult::Evicted
    );

    // Enqueue a P3 job lower than everything left (P0, P1, P2, P2) -> refused into overflow ring!
    assert_eq!(
        sched.enqueue(
            &host,
            &MaintReq::new(1, 60, MaintKind::TrackProbe),
            &mut tok
        ),
        EnqResult::Full
    );

    // Claim the P0 QuarantineMark; enqueue same key while claimed -> sets rerun flag!
    let Some(c) = sched.claim(&host, 0, true, false, &mut tok) else {
        panic!("expected claim");
    };
    assert_eq!(c.rel, 50);
    let cur = MaintCursor {
        active: true,
        ..MaintCursor::default()
    };
    sched.set_cursor(&c, cur, &mut tok);
    assert_eq!(
        sched.enqueue(
            &host,
            &MaintReq::new(1, 50, MaintKind::QuarantineMark),
            &mut tok
        ),
        EnqResult::Coalesced
    );
    assert!(sched.complete(&host, &c, StepOutcome::Done, &mut tok));

    // Because `rerun` was set, rel 50 is immediately re-queued and claimable again!
    let Some(c_rerun) = sched.claim(&host, 0, true, false, &mut tok) else {
        panic!("expected rerun claim");
    };
    assert_eq!(c_rerun.rel, 50);
    assert!(sched.complete(&host, &c_rerun, StepOutcome::Done, &mut tok));

    // Freeing a slot automatically re-queues the refused rel 60 from the overflow ring!
    let rows = sched.snapshot_rows(host.now_us(), &tok);
    assert!(rows.iter().any(|r| r.rel == 60));
}

#[test]
fn dead_pid_reaper_lapsed_lease_and_worker_pools() {
    assert_eq!(fast_reserve(1), 0);
    assert_eq!(fast_reserve(2), 1);
    assert_eq!(fast_reserve(6), 2);

    let sched = MaintScheduler::with_capacity(64, 4, 1_000);
    let host = FakeHost::new(50_000, 200);
    let mut tok = LockToken::root();

    // Reserve two workers: one starts and dies mid-claim, one never starts (lapses after 30s).
    let Some(t_run) = sched.worker_reserve(&host, 1, PacerTier::P0, &mut tok) else {
        panic!("expected fast worker ticket");
    };
    assert!(sched.worker_started(t_run, 1, 200, 1, &mut tok));

    let Some(_t_lapse) = sched.worker_reserve(&host, 2, PacerTier::P1, &mut tok) else {
        panic!("expected heavy worker ticket");
    };
    assert_eq!(sched.active_workers(), 2);

    // Enqueue and claim a job as PID 200, plus hold a relation lock as PID 200.
    assert_eq!(
        sched.enqueue(
            &host,
            &MaintReq::new(1, 333, MaintKind::SlabFlush),
            &mut tok
        ),
        EnqResult::Queued
    );
    let Some(claim) = sched.claim(&host, 1, true, false, &mut tok) else {
        panic!("expected claim");
    };
    sched.progress(
        &claim,
        MaintPhase::Write,
        MaintLive {
            done: 5,
            total: 10,
            bytes_written: 4096,
            ..MaintLive::default()
        },
        &mut tok,
    );
    assert!(sched.rel_hold_acquire(1, 444, 200, 1, &mut tok));

    // Kill PID 200 and advance clock past the 30s startup lease!
    host.kill_pid(200);
    host.advance(MAINT_LEASE_US + 1);

    let reaped = sched.reap(&host, &mut tok);
    assert_eq!(reaped, 1);
    assert_eq!(sched.active_workers(), 0);

    let st = sched.status(&tok);
    assert_eq!(st.stats.reclaimed, 1);
    assert_eq!(st.stats.lease_lapsed, 1);
    assert_eq!(st.claimed, 0);
    assert_eq!(st.queued[PacerTier::P0.index()], 1);

    // Reclaimed job carries incremented failures/crashes and backoff, and becomes runnable once backoff passes.
    let rel_st = sched.rel_state(1, 333, &tok);
    assert!(!rel_st.running);
    assert_eq!(rel_st.last_skip, SkipReason::Error);
    assert!(rel_st.next_retry > host.now_us());

    host.set_pid(201);
    host.set_now(rel_st.next_retry + 1);
    let Some(reclaimed_claim) = sched.claim(&host, 1, true, false, &mut tok) else {
        panic!("expected reclaimed claim after backoff");
    };
    assert_eq!(reclaimed_claim.failures, 1);
    assert_eq!(reclaimed_claim.crashes, 1);
}

#[test]
fn cold_deferral_and_tail_cursor_roundtrip() {
    let sched = MaintScheduler::with_capacity(64, 4, 1_000);
    let host = FakeHost::new(1_000, 300);
    let mut tok = LockToken::root();

    assert_eq!(
        sched.enqueue(
            &host,
            &MaintReq::new(1, 10, MaintKind::TailShrink),
            &mut tok
        ),
        EnqResult::Queued
    );
    host.set_defer_cold(1, true);
    // Paced claim respects pacer cold deferral.
    assert!(sched.claim(&host, 0, true, true, &mut tok).is_none());

    // After 300s (`MAINT_DEFER_STARVE_US`), starved cold work bypasses deferral!
    host.advance(300 * 1_000_000);
    let Some(c) = sched.claim(&host, 0, true, true, &mut tok) else {
        panic!("starved cold work should bypass pacer deferral after 300s");
    };
    assert_eq!(c.kind, MaintKind::TailShrink);

    // Tail cursor and clean stamp round-trip.
    let tc = TailCursor {
        key: [7u8; 32],
        cycle_hw: 512,
        stalls: 1,
        progress: true,
    };
    sched.set_tail_cursor(1, 10, tc, &mut tok);
    assert_eq!(sched.tail_cursor(1, 10, &tok), tc);
    sched.set_tail_cursor(1, 10, TailCursor::default(), &mut tok);
    assert_eq!(sched.tail_cursor(1, 10, &tok), TailCursor::default());

    let stamp = CleanStamp {
        db: 1,
        spc: 1663,
        relnum: 99,
        high_water: 128,
        manifest_version: 5,
        ..CleanStamp::default()
    };
    sched.set_clean_stamp(stamp, &mut tok);
    assert_eq!(sched.clean_stamp(1, 1663, 99, &tok), Some(stamp));
}
