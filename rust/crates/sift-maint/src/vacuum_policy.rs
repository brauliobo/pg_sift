//! VACUUM rewrite budget, shrink worthiness, and parallel-VACUUM owed-work policy
//! (`src/core/maint/{vacuum,cut}.c`).

/// Minimum absolute blocks reclaimed before a file truncation / shrink is worthwhile.
pub const SHRINK_MIN_BLOCKS: u64 = 16;
/// Minimum fraction (5%) of total file blocks reclaimed for large relations.
pub const SHRINK_MIN_PERCENT: u64 = 5;

/// Convert `sift.vacuum_rewrite_limit` (in MiB; `0` = unlimited) to a byte cap
/// (`sift_vacuum_rewrite_cap`).
#[inline]
pub const fn rewrite_cap(vacuum_rewrite_limit_mb: u32) -> u64 {
    if vacuum_rewrite_limit_mb == 0 {
        u64::MAX
    } else {
        (vacuum_rewrite_limit_mb as u64) << 20
    }
}

/// Bytes of rewriting a VACUUM pass may start (`sift_vacuum_rewrite_budget`).
///
/// Only non-aggressive autovacuum workers are held to `vacuum_rewrite_limit_mb`;
/// `VACUUM FREEZE`, anti-wraparound, and explicit user `VACUUM` are never cut short.
#[inline]
pub const fn rewrite_budget(
    vacuum_rewrite_limit_mb: u32,
    aggressive: bool,
    is_autovacuum: bool,
) -> u64 {
    if aggressive || !is_autovacuum {
        u64::MAX
    } else {
        rewrite_cap(vacuum_rewrite_limit_mb)
    }
}

/// Decide whether reclaiming `reclaimable_blocks` out of `total_blocks` justifies
/// taking the exclusive lock / relocation work of a shrink (`sift_maint_space_worth`).
#[inline]
pub const fn space_worth(reclaimable_blocks: u64, total_blocks: u64) -> bool {
    if reclaimable_blocks < SHRINK_MIN_BLOCKS || total_blocks == 0 {
        return false;
    }
    reclaimable_blocks.saturating_mul(100) >= total_blocks.saturating_mul(SHRINK_MIN_PERCENT)
}

/// Action decided by [`VacuumRewritePolicy`] after each VACUUM merge step.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum VacuumPolicyAction {
    /// Continue merging within this VACUUM pass.
    Continue,
    /// Stop merging for this pass; remaining merges are deferred to background maintenance.
    DeferToBackground { written_bytes: u64 },
    /// Defer space reclamation to transaction pre-commit (parallel VACUUM has no XID/snapshot).
    DeferToPreCommit,
}

/// Stateful VACUUM rewrite-budget tracker for one VACUUM pass.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct VacuumRewritePolicy {
    budget_bytes: u64,
    written_bytes: u64,
    steps_completed: u32,
}

impl VacuumRewritePolicy {
    pub const fn new(vacuum_rewrite_limit_mb: u32, aggressive: bool, is_autovacuum: bool) -> Self {
        Self {
            budget_bytes: rewrite_budget(vacuum_rewrite_limit_mb, aggressive, is_autovacuum),
            written_bytes: 0,
            steps_completed: 0,
        }
    }

    #[inline]
    pub const fn budget_bytes(&self) -> u64 {
        self.budget_bytes
    }

    #[inline]
    pub const fn written_bytes(&self) -> u64 {
        self.written_bytes
    }

    /// Record a completed merge step that wrote `bytes` and evaluate whether another
    /// merge step may run in this VACUUM pass.
    pub fn record_step(&mut self, bytes: u64) -> VacuumPolicyAction {
        self.written_bytes = self.written_bytes.saturating_add(bytes);
        self.steps_completed = self.steps_completed.saturating_add(1);
        if self.written_bytes >= self.budget_bytes {
            VacuumPolicyAction::DeferToBackground {
                written_bytes: self.written_bytes,
            }
        } else {
            VacuumPolicyAction::Continue
        }
    }

    /// Decide whether a space/truncation cleanup step must be deferred to pre-commit
    /// because VACUUM is running inside a parallel worker without a transaction ID or snapshot.
    #[inline]
    pub const fn check_parallel_space_step(
        in_parallel_mode: bool,
        has_active_snapshot: bool,
    ) -> VacuumPolicyAction {
        if in_parallel_mode || !has_active_snapshot {
            VacuumPolicyAction::DeferToPreCommit
        } else {
            VacuumPolicyAction::Continue
        }
    }
}
