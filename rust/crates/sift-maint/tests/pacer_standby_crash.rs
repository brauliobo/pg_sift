//! Tests for OLTP pacer transitions, 8-slot StandbyHorizonRing, standby WAL lag thresholds,
//! unified WAL+page budget, step FSM backoff, vacuum rewrite policy, and crash-loop →
//! `QuarRegistry` escalation.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::thread;

use sift_maint::{
    CRASH_LIMIT, CrashEvent, CrashTracker, DEFER_CAP_US, HORIZON_SAMPLE_SECS, MaintHost, MaintKind,
    MaintScheduler, PaceLoad, PacerMode, PacerState, PacerTier, ReplicationKind, STANDBY_DEFER_LAG,
    STANDBY_SAFE_LAG_SECS, STANDBY_SLOW_LAG, StandbyHorizonRing, StepBudget, StepErrorKind,
    StepOutcome, VacuumPolicyAction, VacuumRewritePolicy, WalRateBucket, WalSenderSample,
    WalSenderState, WorkerTicket, blocks_tail, classify_error, decide, delay_ms, evaluate_senders,
    f2_step_budget, kind_backoff_us, next_connect_backoff_us, pace_deadline_us, pace_units,
    rewrite_budget, space_worth, wraparound_urgent,
};
use sift_quarantine::{QuarKey, QuarRegistry};
use sift_shm::{LockToken, Oid};

#[derive(Debug)]
struct ClockHost {
    now_us: AtomicI64,
}

impl ClockHost {
    fn new(now_us: i64) -> Self {
        Self {
            now_us: AtomicI64::new(now_us),
        }
    }
}

impl MaintHost for ClockHost {
    fn now_us(&self) -> i64 {
        self.now_us.load(Ordering::Acquire)
    }

    fn self_pid(&self) -> i32 {
        999
    }

    fn pid_alive(&self, _pid: i32) -> bool {
        true
    }

    fn spawn_worker(&self, _db: Oid, _ticket: WorkerTicket) -> bool {
        true
    }
}

#[test]
fn oltp_pacer_mode_transitions_cold_pass_and_starvation_yield() {
    // Pure decision law transitions: Full -> Moderate -> Throttled
    let d_full = decide(PaceLoad {
        active_oltp: 1,
        cpu_slots: 8,
        lat_ewma_us: 1_000,
        lat_base_us: 1_000,
        lock_yields: 0,
    });
    assert_eq!(d_full.mode, PacerMode::Full);
    assert_eq!(delay_ms(d_full, PacerTier::P0, 5), Some(0));
    assert_eq!(delay_ms(d_full, PacerTier::P1, 5), Some(5));

    let d_mod = decide(PaceLoad {
        active_oltp: 3,
        cpu_slots: 8,
        lat_ewma_us: 1_000,
        lat_base_us: 1_000,
        lock_yields: 0,
    });
    assert_eq!(d_mod.mode, PacerMode::Moderate);
    assert_eq!(delay_ms(d_mod, PacerTier::P0, 0), Some(0));
    assert!(delay_ms(d_mod, PacerTier::P1, 0).is_some_and(|d| (2..=15).contains(&d)));
    assert!(delay_ms(d_mod, PacerTier::P2, 0).is_some_and(|d| (10..=30).contains(&d)));

    let d_thr = decide(PaceLoad {
        active_oltp: 6,
        cpu_slots: 8,
        lat_ewma_us: 1_000,
        lat_base_us: 1_000,
        lock_yields: 0,
    });
    assert_eq!(d_thr.mode, PacerMode::Throttled);
    assert!(delay_ms(d_thr, PacerTier::P0, 0).is_some_and(|d| (0..=2).contains(&d)));
    assert!(delay_ms(d_thr, PacerTier::P1, 0).is_some_and(|d| (20..=50).contains(&d)));
    assert_eq!(delay_ms(d_thr, PacerTier::P2, 0), None);
    assert_eq!(delay_ms(d_thr, PacerTier::P3, 0), None);

    // Stateful pacer: lock yield -> Deferred, 120s cold-pass admission, starvation preemption.
    let mut pacer = PacerState::new(9, 2, 10_000);
    pacer.note_lock_yield(55, 1_000_000);
    let dec = pacer.sample(1, 1_500_000);
    assert_eq!(dec.mode, PacerMode::Deferred);
    assert!(pacer.should_defer_cold(PacerTier::P2, 1_500_000));
    assert!(!pacer.should_defer_cold(PacerTier::P0, 1_500_000));

    // After DEFER_CAP_US (120s), one cold step is admitted and the next is deferred again.
    let after_cap = 1_500_000 + DEFER_CAP_US;
    assert!(pacer.cold_ready(PacerTier::P2, after_cap));
    assert!(!pacer.should_defer_cold(PacerTier::P2, after_cap));
    assert!(pacer.should_defer_cold(PacerTier::P2, after_cap + 1));

    // Starvation preemption: P0 starved makes P1/P2/P3 yield, not P0.
    pacer.note_starved(PacerTier::P0, 2_000_000);
    assert!(!pacer.should_yield(PacerTier::P0, 2_500_000));
    assert!(pacer.should_yield(PacerTier::P1, 2_500_000));
    assert!(pacer.should_yield(PacerTier::P3, 2_500_000));
    pacer.clear_starved(PacerTier::P0);
    assert!(!pacer.should_yield(PacerTier::P1, 2_500_000));
}

#[test]
fn standby_horizon_ring_lag_wraparound_and_concurrency() {
    let ring = Arc::new(StandbyHorizonRing::new());
    let base = 1_000_000_000i64;
    let step = HORIZON_SAMPLE_SECS * 1_000_000;

    // Record samples every 15s for 120s.
    for i in 0..8i64 {
        assert!(ring.record(base + i * step, 1000 + (i as u64) * 100));
        // Too soon (< 15s) returns false.
        assert!(!ring.record(base + i * step + 1_000_000, 9999));
    }
    assert_eq!(ring.sample_count(), 8);

    // At t = base + 7 * 15s (105s elapsed), newest sample >= 60s old is at t = base + 3 * 15s (45s -> 60s old) => horizon 1300.
    let now = base + 7 * step;
    let lag = ring.lagged(now, 2000);
    assert_eq!(lag, 1300);
    assert_eq!(
        ring.safe_horizon(now, 2000, true, true, true, false, false),
        1300
    );
    // urgent_freeze bypasses lag!
    assert_eq!(
        ring.safe_horizon(now, 2000, true, true, true, true, false),
        2000
    );
    // wraparound emergency check
    assert!(wraparound_urgent(150_000_000, 10_000_000, 200_000_000));
    assert!(!wraparound_urgent(50_000_000, 10_000_000, 200_000_000));

    // Concurrent readers + writer on StandbyHorizonRing never observe invalid/torn values.
    let stop = Arc::new(AtomicBool::new(false));
    let r_writer = Arc::clone(&ring);
    let w_handle = thread::spawn(move || {
        for k in 8..200i64 {
            let _ = r_writer.record(base + k * step, 1000 + (k as u64) * 100);
        }
    });
    let r_reader = Arc::clone(&ring);
    let stop_r = Arc::clone(&stop);
    let r_handle = thread::spawn(move || {
        while !stop_r.load(Ordering::Acquire) {
            let h = r_reader.lagged(
                base + 100 * step + STANDBY_SAFE_LAG_SECS * 1_000_000,
                50_000,
            );
            assert!((1000..=50_000).contains(&h));
        }
    });
    assert!(w_handle.join().is_ok());
    stop.store(true, Ordering::Release);
    assert!(r_handle.join().is_ok());
}

#[test]
fn standby_lag_thresholds_and_wal_budget() {
    let insert_lsn = 200u64 << 20;
    let senders = [
        // Receive-only pg_receivewal (apply=0, received>0) -> MUST be ignored!
        WalSenderSample {
            pid: 10,
            kind: ReplicationKind::Physical,
            state: WalSenderState::Streaming,
            sync_priority: 1,
            apply_lsn: 0,
            write_lsn: insert_lsn - (100 << 20),
            flush_lsn: insert_lsn - (100 << 20),
        },
        // Logical replication slot -> ignored.
        WalSenderSample {
            pid: 11,
            kind: ReplicationKind::Logical,
            state: WalSenderState::Streaming,
            sync_priority: 1,
            apply_lsn: insert_lsn - (150 << 20),
            write_lsn: insert_lsn,
            flush_lsn: insert_lsn,
        },
        // Active physical standby lagging 20 MiB (>= 16 MiB slow, < 64 MiB defer).
        WalSenderSample {
            pid: 12,
            kind: ReplicationKind::Physical,
            state: WalSenderState::Streaming,
            sync_priority: 1,
            apply_lsn: insert_lsn - (20 << 20),
            write_lsn: insert_lsn,
            flush_lsn: insert_lsn,
        },
    ];
    let st = evaluate_senders(insert_lsn, &senders, false);
    assert_eq!(st.active_replaying, 1);
    assert_eq!(st.max_lag_bytes, 20 << 20);
    assert!(st.should_slow && st.max_lag_bytes >= STANDBY_SLOW_LAG);
    assert!(!st.should_defer);
    assert!(!blocks_tail(true, st));

    // Add a lagging physical standby at 70 MiB (>= 64 MiB defer).
    let mut lagging = senders.to_vec();
    lagging.push(WalSenderSample {
        pid: 13,
        kind: ReplicationKind::Physical,
        state: WalSenderState::Catchup,
        sync_priority: 0,
        apply_lsn: insert_lsn - (70 << 20),
        write_lsn: insert_lsn - (65 << 20),
        flush_lsn: insert_lsn - (65 << 20),
    });
    let st2 = evaluate_senders(insert_lsn, &lagging, false);
    assert_eq!(st2.active_replaying, 2);
    assert!(st2.max_lag_bytes >= STANDBY_DEFER_LAG);
    assert!(st2.should_defer);
    assert!(blocks_tail(true, st2));
    assert!(!blocks_tail(false, st2));

    // WAL token bucket + page deadline + step budget
    assert_eq!(f2_step_budget(true), 32 << 20);
    assert_eq!(f2_step_budget(false), 64 << 20);
    let mut acc = 0u64;
    assert_eq!(pace_units(&mut acc, 35), 2);
    assert_eq!(acc, 3);
    let bucket = WalRateBucket::new();
    let due = bucket.reserve(1_000_000, 256 * 1024, 1024);
    assert!(due > 1_000_000);
    let unified = pace_deadline_us(1_000_000, due, 2, 10);
    assert!(unified >= due && unified >= 1_020_000);
}

#[test]
fn crash_loop_escalates_to_quarantine_and_schedules_mark() {
    let sched = MaintScheduler::with_capacity(64, 4, 2_000);
    let host = ClockHost::new(10_000_000);
    let quar = QuarRegistry::new();
    let mut tracker = CrashTracker::new();
    let mut tok = LockToken::root();

    let db = 5;
    let rel = 777;
    let key = QuarKey::new(db, 1663, 7770);

    // Crashes 1..CRASH_LIMIT-1 seed exponential backoff without quarantining.
    for expected in 1..CRASH_LIMIT {
        tracker.crash_begin(0, db, rel, MaintKind::CompactPart, 500 + expected as i32);
        let events = tracker.reap_leftovers(&sched, &host, &quar, &mut tok, |_, _| key);
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0],
            CrashEvent::BackedOff { crashes, .. } if crashes == expected
        ));
        assert!(!quar.is_active(key, &tok));
    }

    // 3rd crash (`CRASH_LIMIT = 3`) escalates into `QuarRegistry` AND enqueues P0 QuarantineMark!
    tracker.crash_begin(0, db, rel, MaintKind::CompactPart, 503);
    let events = tracker.reap_leftovers(&sched, &host, &quar, &mut tok, |_, _| key);
    assert_eq!(events.len(), 1);
    assert!(matches!(
        events[0],
        CrashEvent::EscalatedToQuarantine {
            crashes: CRASH_LIMIT,
            ..
        }
    ));
    assert!(quar.is_active(key, &tok));
    assert!(quar.needs_mark(key, false, &tok));
    assert_eq!(
        tracker.quarantine_reason(db, rel).as_deref(),
        Some("maintenance crashed the server 3 times")
    );

    // Highest-priority claim in scheduler is now P0 `QuarantineMark`!
    let Some(claim) = sched.claim(&host, db, true, false, &mut tok) else {
        panic!("expected QuarantineMark claim after crash escalation");
    };
    assert_eq!(claim.kind, MaintKind::QuarantineMark);
    assert_eq!(claim.tier, PacerTier::P0);
}

#[test]
fn step_fsm_backoff_and_vacuum_policy() {
    // L0 drain backoff caps at 30s; general backoff grows up to 3600s.
    assert_eq!(kind_backoff_us(MaintKind::SlabFlush, 10, 1_000), 30_000_000);
    assert!(kind_backoff_us(MaintKind::CompactPart, 10, 1_000) > 30_000_000);
    assert_eq!(next_connect_backoff_us(0), 2_000_000);
    assert_eq!(next_connect_backoff_us(40_000_000), 60_000_000);

    assert_eq!(
        classify_error(StepErrorKind::LockNotAvailable),
        (sift_maint::SkipReason::LockBusy, StepOutcome::Busy)
    );
    assert_eq!(
        classify_error(StepErrorKind::RelationGone),
        (sift_maint::SkipReason::None, StepOutcome::Gone)
    );

    let mut budget = StepBudget::new(1024, false);
    assert!(budget.can_write(2048, true)); // first indivisible write always permitted
    budget.record_write(600);
    assert!(!budget.can_write(600, false));
    assert!(budget.cap_yielded);

    // Vacuum rewrite budget & shrink worthiness
    assert_eq!(rewrite_budget(16, false, true), 16 << 20);
    assert_eq!(rewrite_budget(16, true, true), u64::MAX);
    assert_eq!(rewrite_budget(16, false, false), u64::MAX);
    assert!(!space_worth(10, 100));
    assert!(space_worth(20, 100));
    assert!(!space_worth(20, 1000));

    let mut vac = VacuumRewritePolicy::new(1, false, true);
    assert_eq!(vac.record_step(512 * 1024), VacuumPolicyAction::Continue);
    assert_eq!(
        vac.record_step(600 * 1024),
        VacuumPolicyAction::DeferToBackground {
            written_bytes: (512 + 600) * 1024
        }
    );
    assert_eq!(
        VacuumRewritePolicy::check_parallel_space_step(true, true),
        VacuumPolicyAction::DeferToPreCommit
    );
}
