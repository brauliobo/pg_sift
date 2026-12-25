//! Pure-Rust quarantine orchestration rules and persistence/reap planners
//! (`src/core/quarantine/{quarantine.c, qset_host.c}`).

use crate::types::QuarSkip;

/// PostgreSQL SQLSTATE constants for non-quarantinable errors.
pub const ERRCODE_FEATURE_NOT_SUPPORTED: i32 = 0x0A000;
pub const ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE: i32 = 0x55000;

/// Metapage quarantine flag bit (`SIFT_META_QUARANTINED`).
pub const SIFT_META_QUARANTINED: u32 = 0x0004_0000;

/// Format peek status matching `SiftFmtStatus`.
pub const SIFT_FMT_KNOWN: u32 = 1;

/// Decides whether `sift_quarantine_needs_mark` is eligible to check shared memory.
#[inline]
pub const fn can_check_needs_mark(is_sift: bool, in_recovery: bool, is_temp: bool) -> bool {
    is_sift && !in_recovery && !is_temp
}

/// Decides whether `ask_persist` should enqueue a background mark request.
#[inline]
pub const fn can_ask_persist(
    in_recovery: bool,
    under_postmaster: bool,
    is_parallel_worker: bool,
    is_temp: bool,
) -> bool {
    !in_recovery && under_postmaster && !is_parallel_worker && !is_temp
}

/// Decides whether `persist_before_write` may attempt synchronous metapage flagging.
#[inline]
pub const fn can_persist_before_write(
    already_persisted: bool,
    persisting_now: bool,
    in_recovery: bool,
    is_parallel_worker: bool,
    is_temp: bool,
    unflaggable: bool,
) -> bool {
    !already_persisted
        && !persisting_now
        && !in_recovery
        && !is_parallel_worker
        && !is_temp
        && !unflaggable
}

/// Action taken by `persist_before_write` after peeking Block 0.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PersistWriteStep {
    /// Block 0 already carries `SIFT_META_QUARANTINED`: mark persisted in shm and return true.
    AlreadyFlagged,
    /// Metapage supports `quarantine_on_write`: invoke `flag_index` under guard.
    FlagNow,
    /// Cannot flag inline: return false.
    Skip,
}

/// Evaluates `persist_before_write` next step from Block 0 peek fields.
#[inline]
pub const fn plan_persist_before_write(
    peek_status: u32,
    peek_flags: u32,
    supports_on_write: bool,
) -> PersistWriteStep {
    if (peek_flags & SIFT_META_QUARANTINED) != 0 {
        PersistWriteStep::AlreadyFlagged
    } else if peek_status == SIFT_FMT_KNOWN && supports_on_write {
        PersistWriteStep::FlagNow
    } else {
        PersistWriteStep::Skip
    }
}

/// Decides whether a captured SQLSTATE should be recorded as index corruption.
#[inline]
pub const fn should_record_damage_sqlstate(
    sqlerrcode: i32,
    feat_not_supported: i32,
    obj_not_in_prereq: i32,
) -> bool {
    sqlerrcode != feat_not_supported && sqlerrcode != obj_not_in_prereq
}

/// Decides whether a quarantine skip needs synchronous persistence before write.
#[inline]
pub const fn skip_wants_sync_persist(kind: QuarSkip, local_persisted: bool) -> bool {
    matches!(kind, QuarSkip::Write) && !local_persisted
}

/// Decides whether a quarantine skip should refuse a unique index write with ERROR.
#[inline]
pub const fn skip_refuses_unique_write(kind: QuarSkip, is_unique: bool) -> bool {
    matches!(kind, QuarSkip::Write) && is_unique
}

/// Decides whether `sift_quarantine_rows` should re-publish and re-collect after reaping.
#[inline]
pub const fn should_retry_rows_after_reap(
    has_shm: bool,
    reaped: bool,
    has_top_xid: bool,
    overflowed: u32,
) -> bool {
    has_shm && reaped && !has_top_xid && overflowed > 0
}
