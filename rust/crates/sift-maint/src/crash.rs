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

/// Number of crashes before automatic escalation to quarantine (`SIFT_MAINT_CRASH_LIMIT`).
pub const CRASH_LIMIT: u32 = 3;
