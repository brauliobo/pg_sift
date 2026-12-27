//! Adaptive OLTP pacer (`src/core/maint/pacer.c`).
//!
//! Computes `Full` / `Moderate` / `Throttled` / `Deferred` modes from active OLTP
//! concurrency, EWMA/base scan latency spike ratio, and DDL/foreground lock yields,
//! plus tier-starvation preemption and 120s cold-pass pacing.

use crate::types::PacerTier;

/// Slow baseline floor (1 ms): faster scans never trigger a latency spike.
pub const LAT_FLOOR_US: u64 = 1_000;
/// Under a sustained `Throttled` spell, let one cold (P2/P3) step start per 120 s.
pub const DEFER_CAP_US: i64 = 120 * 1_000_000;
/// Idle foreground decay threshold (1 s).
pub const FG_IDLE_US: i64 = 1_000_000;
/// Quiet foreground decay threshold when no backend is running (100 ms).
pub const FG_QUIET_US: i64 = 100_000;

/// Operating regime decided by the OLTP pacer (`SiftPacerMode`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum PacerMode {
    #[default]
    Full = 0,
    Moderate = 1,
    Throttled = 2,
    Deferred = 3,
}

/// Inputs to the pure pacer decision law (`SiftPaceLoad`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PaceLoad {
    /// Client backends currently running a statement.
    pub active_oltp: u32,
    /// CPU capacity slots after reserving one core for maintenance (floored at 2).
    pub cpu_slots: u32,
    /// Fast EWMA (1/16) of foreground scan duration in microseconds.
    pub lat_ewma_us: u64,
    /// Slow baseline (1/256) of foreground scan duration in microseconds.
    pub lat_base_us: u64,
    /// Recent foreground lock yields observed.
    pub lock_yields: u32,
}

/// Output of the pure pacer law (`SiftPaceDecision`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PaceDecision {
    pub mode: PacerMode,
    /// Progress within the current regime in per-mille (`0..=1000`).
    pub share_pm: i32,
}

/// Compute `cpu_slots` after reserving one core for maintenance, floored at 2.
#[inline]
pub const fn effective_cpu_slots(total_cores: u32) -> u32 {
    let rem = total_cores.saturating_sub(1);
    if rem < 2 { 2 } else { rem }
}

#[inline]
fn share_pm_of(share: f64) -> i32 {
    let clamped = share.clamp(0.0, 1.0);
    (clamped * 1000.0 + 0.5) as i32
}

#[inline]
const fn lerp(lo: i32, hi: i32, share_pm: i32) -> i32 {
    lo + (hi - lo) * share_pm / 1000
}

/// Pure OLTP pacer law matching `sift_pacer_decide`.
pub fn decide(load: PaceLoad) -> PaceDecision {
    let denom = load.cpu_slots.max(2) as f64;
    let heavy = (load.active_oltp as f64) / denom;
    let busy = if load.active_oltp < 2 { 0.0 } else { heavy };
    let spike = (load.lat_ewma_us as f64) / (load.lat_base_us.max(LAT_FLOOR_US) as f64);

    if heavy >= 0.75 || spike >= 2.5 || load.lock_yields > 0 {
        let share = ((heavy - 0.75) / 0.75).max((spike - 2.5) / 2.5);
        return PaceDecision {
            mode: PacerMode::Throttled,
            share_pm: share_pm_of(share),
        };
    }
    if busy >= 0.25 || spike >= 1.5 {
        let share = ((busy - 0.25) / 0.5).max(spike - 1.5);
        return PaceDecision {
            mode: PacerMode::Moderate,
            share_pm: share_pm_of(share),
        };
    }
    PaceDecision {
        mode: PacerMode::Full,
        share_pm: 0,
    }
}

/// Sleep duration in milliseconds per 16 pages (128 KiB) for `tier` under `decision`.
///
/// Returns `None` (`-1` in C) when `tier` is deferred and must not start (`P2`/`P3`
/// under `Throttled` or `Deferred`).
pub const fn delay_ms(decision: PaceDecision, tier: PacerTier, base_delay_ms: i32) -> Option<i32> {
    let base = if base_delay_ms < 0 { 0 } else { base_delay_ms };
    match decision.mode {
        PacerMode::Full => match tier {
            PacerTier::P0 => Some(0),
            PacerTier::P1 | PacerTier::P2 | PacerTier::P3 => Some(base),
        },
        PacerMode::Moderate => match tier {
            PacerTier::P0 => Some(0),
            PacerTier::P1 => {
                let d = lerp(2, 15, decision.share_pm);
                Some(if d > base { d } else { base })
            }
            PacerTier::P2 | PacerTier::P3 => {
                let d = lerp(10, 30, decision.share_pm);
                Some(if d > base { d } else { base })
            }
        },
        PacerMode::Throttled | PacerMode::Deferred => match tier {
            PacerTier::P0 => Some(lerp(0, 2, decision.share_pm)),
            PacerTier::P1 => {
                let d = lerp(20, 50, decision.share_pm);
                Some(if d > base { d } else { base })
            }
            PacerTier::P2 | PacerTier::P3 => None,
        },
    }
}
