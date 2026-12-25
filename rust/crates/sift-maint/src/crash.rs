//! Maintenance crash-loop tracker and automatic `QuarRegistry` escalation
//! (`src/core/maint/crash.c`).
//!
//! Each worker records an active crash marker before running a step and clears it
//! upon normal completion. If a backend crashes mid-step, [`CrashTracker::reap_leftovers`]
//! increments the `(db, rel, kind)` crash count:
//! - While `crashes < CRASH_LIMIT` (3): enqueues the job with exponential backoff and
//!   seeds `failures = crashes` / `crashes = crashes`.
//! - Once `crashes >= CRASH_LIMIT`: escalates to `QuarRegistry` (`record_crash_quarantine`)
//!   and enqueues a `P0` `MaintKind::QuarantineMark` step to persist Block 0.

use std::collections::HashMap;

use sift_quarantine::{QuarKey, QuarRegistry};
use sift_shm::{LEVEL_NONE, LockToken, Oid};

use crate::sched::MaintScheduler;
use crate::step_fsm::kind_backoff_us;
use crate::types::{MaintHost, MaintKind, MaintReq};

/// Number of crashes before automatic escalation to quarantine (`SIFT_MAINT_CRASH_LIMIT`).
pub const CRASH_LIMIT: u32 = 3;

/// Active in-flight worker crash marker (`run_<worker>`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct CrashMarker {
    pub worker: usize,
    pub db: Oid,
    pub rel: Oid,
    pub kind: MaintKind,
    pub pid: i32,
}

/// Outcome produced for each leftover crash marker reaped after a crash/restart.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CrashEvent {
    /// Crash count below `CRASH_LIMIT`; re-enqueued with backoff.
    BackedOff {
        db: Oid,
        rel: Oid,
        kind: MaintKind,
        crashes: u32,
        backoff_us: i64,
    },
    /// Crash count reached `CRASH_LIMIT`; escalated to `QuarRegistry` + `QuarantineMark`.
    EscalatedToQuarantine {
        db: Oid,
        rel: Oid,
        kind: MaintKind,
        crashes: u32,
        reason: String,
    },
}

/// Pure-Rust state machine tracking active crash markers and persistent crash counters.
#[derive(Clone, Debug, Default)]
pub struct CrashTracker {
    active_markers: HashMap<usize, CrashMarker>,
    crash_counts: HashMap<(Oid, Oid, MaintKind), u32>,
}

impl CrashTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Write an in-flight crash marker before a worker executes a step (`sift_maint_crash_begin`).
    pub fn crash_begin(&mut self, worker: usize, db: Oid, rel: Oid, kind: MaintKind, pid: i32) {
        self.active_markers.insert(
            worker,
            CrashMarker {
                worker,
                db,
                rel,
                kind,
                pid,
            },
        );
    }

    /// Clear the worker's crash marker after a step finishes cleanly (`sift_maint_crash_end`).
    pub fn crash_end(&mut self, worker: usize) {
        self.active_markers.remove(&worker);
    }

    /// Reset crash counter for one `(db, rel, kind)` triple after successful completion.
    pub fn delete_count(&mut self, db: Oid, rel: Oid, kind: MaintKind) {
        self.crash_counts.remove(&(db, rel, kind));
    }

    /// Clear all crash counters for `(db, rel)` (e.g., on `REINDEX` or `DROP`).
    pub fn clear_rel_counts(&mut self, db: Oid, rel: Oid) {
        self.crash_counts
            .retain(|&(d, r, _), _| !(d == db && r == rel));
    }

    /// Current crash count for `(db, rel, kind)`.
    pub fn count(&self, db: Oid, rel: Oid, kind: MaintKind) -> u32 {
        self.crash_counts
            .get(&(db, rel, kind))
            .copied()
            .unwrap_or(0)
    }

    /// Format quarantine reason if any kind on `(db, rel)` reached `CRASH_LIMIT`.
    pub fn quarantine_reason(&self, db: Oid, rel: Oid) -> Option<String> {
        let max_crashes = self
            .crash_counts
            .iter()
            .filter(|&(&(d, r, _), _)| d == db && r == rel)
            .map(|(_, &c)| c)
            .max()
            .unwrap_or(0);
        if max_crashes < CRASH_LIMIT {
            return None;
        }
        Some(format!(
            "maintenance crashed the server {max_crashes} times"
        ))
    }

    /// Reap all leftover crash markers, updating counters, seeding backoff on the
    /// scheduler, and escalating any `>= CRASH_LIMIT` relation into [`QuarRegistry`]
    /// + scheduling `MaintKind::QuarantineMark`.
    ///
    /// `locator_for_rel(db, rel)` resolves `(db, rel)` to its [`QuarKey`] for quarantine.
    pub fn reap_leftovers<F>(
        &mut self,
        sched: &MaintScheduler,
        host: &dyn MaintHost,
        quarantine: &QuarRegistry,
        tok: &mut LockToken<LEVEL_NONE>,
        mut locator_for_rel: F,
    ) -> Vec<CrashEvent>
    where
        F: FnMut(Oid, Oid) -> QuarKey,
    {
        let now = host.now_us();
        let naptime_ms = sched.naptime_ms(tok);
        let markers: Vec<CrashMarker> = self.active_markers.drain().map(|(_, m)| m).collect();
        let mut events = Vec::with_capacity(markers.len());

        for m in markers {
            let entry = self.crash_counts.entry((m.db, m.rel, m.kind)).or_insert(0);
            *entry = entry.saturating_add(1);
            let crashes = *entry;

            if crashes >= CRASH_LIMIT {
                let reason = format!("maintenance crashed the server {crashes} times");
                let key = locator_for_rel(m.db, m.rel);
                quarantine.record_crash_quarantine(key, m.rel, &reason, now, tok);
                let qreq = MaintReq::new(m.db, m.rel, MaintKind::QuarantineMark);
                let _ = sched.enqueue(host, &qreq, tok);
                events.push(CrashEvent::EscalatedToQuarantine {
                    db: m.db,
                    rel: m.rel,
                    kind: m.kind,
                    crashes,
                    reason,
                });
            } else {
                let backoff_us = kind_backoff_us(m.kind, crashes, naptime_ms);
                let mut req = MaintReq::new(m.db, m.rel, m.kind);
                req.not_before = now.saturating_add(backoff_us);
                let _ = sched.enqueue(host, &req, tok);
                sched.seed_crash_counts(m.db, m.rel, m.kind, crashes, tok);
                events.push(CrashEvent::BackedOff {
                    db: m.db,
                    rel: m.rel,
                    kind: m.kind,
                    crashes,
                    backoff_us,
                });
            }
        }
        events
    }
}
