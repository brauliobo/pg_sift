//! Step retry/backoff FSM, error classification, and write-budget accounting
//! (`src/core/maint/{step,sched}.c`).

use crate::types::{
    MAINT_BACKOFF_MAX_MS, MAINT_L0_BACKOFF_MAX_MS, MaintKind, SkipReason, StepOutcome,
};

/// Initial database connection backoff (2 seconds).
pub const CONNECT_BACKOFF_US: u32 = 2 * 1_000_000;
/// Maximum database connection backoff (60 seconds).
pub const CONNECT_BACKOFF_MAX_US: u32 = 60 * 1_000_000;

/// Compute exponential failure backoff in microseconds for `(kind, failures, naptime_ms)`.
///
/// Doubles from `naptime_ms` (floored at 1000 ms), capped at `30s` for L0 drain kinds
/// (`SlabFlush`, `PendDelFold`, `L0Settle`) and `3600s` for all other kinds.
pub const fn kind_backoff_us(kind: MaintKind, failures: u32, naptime_ms: u32) -> i64 {
    let base_ms = if naptime_ms < 1_000 {
        1_000u64
    } else {
        naptime_ms as u64
    };
    let cap_ms = if kind.is_l0_drain() {
        MAINT_L0_BACKOFF_MAX_MS
    } else {
        MAINT_BACKOFF_MAX_MS
    };
    let shift = if failures > 20 { 20 } else { failures };
    let mult = 1u64 << shift;
    let ms = base_ms.saturating_mul(mult);
    let clamped = if ms > cap_ms { cap_ms } else { ms };
    (clamped * 1_000) as i64
}

/// Compute the next per-database connection failure backoff (`2s -> 4s -> ... -> 60s`).
#[inline]
pub const fn next_connect_backoff_us(prev_backoff_us: u32) -> u32 {
    if prev_backoff_us == 0 {
        CONNECT_BACKOFF_US
    } else {
        let doubled = prev_backoff_us.saturating_mul(2);
        if doubled > CONNECT_BACKOFF_MAX_US {
            CONNECT_BACKOFF_MAX_US
        } else {
            doubled
        }
    }
}

/// Categories of host/storage errors encountered during a maintenance step.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum StepErrorKind {
    LockNotAvailable,
    DeadlockOrSerialization,
    QueryCanceled,
    OutOfMemoryOrResources,
    Quarantined,
    DependencyQuarantined,
    RelationGone,
    OtherError,
}

/// Classify a step error into `(SkipReason, StepOutcome)` matching `sift_maint_classify_error`.
pub const fn classify_error(err: StepErrorKind) -> (SkipReason, StepOutcome) {
    match err {
        StepErrorKind::LockNotAvailable | StepErrorKind::DeadlockOrSerialization => {
            (SkipReason::LockBusy, StepOutcome::Busy)
        }
        StepErrorKind::QueryCanceled => (SkipReason::PacerOltp, StepOutcome::Deferred),
        StepErrorKind::OutOfMemoryOrResources => {
            (SkipReason::StorageBackpressure, StepOutcome::Deferred)
        }
        StepErrorKind::Quarantined => (SkipReason::Quarantined, StepOutcome::Done),
        StepErrorKind::DependencyQuarantined => (SkipReason::DepQuarantined, StepOutcome::Deferred),
        StepErrorKind::RelationGone => (SkipReason::None, StepOutcome::Gone),
        StepErrorKind::OtherError => (SkipReason::Error, StepOutcome::Failed),
    }
}

/// Per-step write budget & DDL lock-yield tracker (`sift_maint_step_*` in `src/core/maint/step.c`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct StepBudget {
    pub budget_bytes: u64,
    pub written_bytes: u64,
    pub progressed: bool,
    pub lock_yielded: bool,
    pub cap_yielded: bool,
    pub cold_admitted: bool,
}

impl StepBudget {
    pub const fn new(budget_bytes: u64, cold_admitted: bool) -> Self {
        Self {
            budget_bytes,
            written_bytes: 0,
            progressed: false,
            lock_yielded: false,
            cap_yielded: false,
            cold_admitted,
        }
    }

    /// Record `bytes` written by the current step.
    pub fn record_write(&mut self, bytes: u64) {
        self.written_bytes = self.written_bytes.saturating_add(bytes);
        if bytes > 0 {
            self.progressed = true;
        }
    }

    /// Record that the step yielded to a waiting foreground/DDL lock.
    pub fn note_lock_yield(&mut self) {
        self.lock_yielded = true;
    }

    /// True if the step has already spent its write budget.
    #[inline]
    pub const fn spent(&self) -> bool {
        self.written_bytes >= self.budget_bytes
    }

    /// Decide whether a new write of `est_bytes` may start without violating the step budget.
    ///
    /// An `indivisible` unit is always allowed as the very first write (`written_bytes == 0`)
    /// so forward progress is guaranteed even when a single unit exceeds `budget_bytes`.
    pub fn can_write(&mut self, est_bytes: u64, indivisible: bool) -> bool {
        if self.lock_yielded {
            return false;
        }
        if indivisible && self.written_bytes == 0 {
            return true;
        }
        if self.written_bytes.saturating_add(est_bytes) <= self.budget_bytes {
            return true;
        }
        self.cap_yielded = true;
        false
    }
}
