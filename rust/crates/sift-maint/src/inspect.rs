//! Diagnostic snapshots and SQL inspection views (`sift.status`, `sift.maint_pacer`,
//! `sift.jobs`, `src/core/maint/{snapshot,inspect,sql}.c`).

use sift_shm::Oid;

use crate::types::{
    MaintKind, MaintLive, MaintMode, MaintPhase, MaintStats, MaintTally, PacerTier, SkipReason,
};

/// Queue status summary (`SiftMaintStatus`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct MaintStatus {
    pub workers_active: u32,
    pub workers_max: u32,
    pub queued: [u32; PacerTier::COUNT],
    pub claimed: u32,
    pub stats: MaintStats,
}

/// One job row exposed to diagnostic SQL views (`SiftMaintRow`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MaintRow {
    pub pid: i32,
    pub db: Oid,
    pub rel: Oid,
    pub part_id: u64,
    pub kind: MaintKind,
    pub tier: PacerTier,
    pub priority: u32,
    pub phase: MaintPhase,
    pub done: u64,
    pub total: u64,
    pub bytes_written: u64,
    pub live: MaintLive,
    pub started_at: i64,
    pub not_before: i64,
    pub queued: bool,
    pub last_skip: SkipReason,
    pub last_sqlstate: u32,
    pub blocker: SkipReason,
    pub blocked_until: i64,
    pub first_due: i64,
    pub tally: MaintTally,
}

/// Relation-level summary exposed by `sift.status` (`SiftMaintRelState`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RelState {
    pub running: bool,
    pub next_retry: i64,
    pub last_skip: SkipReason,
    pub last_sqlstate: u32,
}

/// Worker configuration diagnostics (`SiftMaintDiag`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct MaintDiag {
    pub mode: MaintMode,
    pub configured_max: u32,
    pub effective_max: u32,
    pub other_bgworkers: u32,
    pub legacy_workers: u32,
    pub async_on: bool,
}

/// Human-readable diagnostic explanation when background maintenance cannot start workers.
pub const fn worker_blocker(diag: &MaintDiag) -> Option<&'static str> {
    if !diag.async_on || matches!(diag.mode, MaintMode::Off) {
        return Some("sift.async_maintenance is off");
    }
    if diag.configured_max == 0 {
        return Some("sift.max_maint_workers is 0");
    }
    if diag.effective_max == 0 {
        return Some("all max_worker_processes slots are occupied by other background workers");
    }
    None
}
