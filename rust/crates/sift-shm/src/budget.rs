//! Cluster-wide memory admission ledger (80% spill / 100% deny) and multiplexed
//! LIFO exit hook registry (`src/core/shm/budget.c`).

/// Soft watermark percentage triggering spill/backpressure.
pub const ADMIT_SOFT_PCT: u64 = 80;

/// Cluster-wide server memory admission pressure state.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum AdmitState {
    /// Below 80% soft watermark (or admission cap disabled `limit == 0`).
    Ok = 0,
    /// `>= 80%` soft watermark and `< 100%` hard limit: spill aggressively.
    Spill = 1,
    /// `>= 100%` hard limit: refuse/backpressure before OOM.
    Deny = 2,
}
