//! Step retry/backoff FSM, error classification, and write-budget accounting
//! (`src/core/maint/{step,sched}.c`).

use crate::types::{MAINT_BACKOFF_MAX_MS, MAINT_L0_BACKOFF_MAX_MS, MaintKind};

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
