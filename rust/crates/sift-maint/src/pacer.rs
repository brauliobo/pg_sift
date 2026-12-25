//! Adaptive OLTP pacer (`src/core/maint/pacer.c`).
//!
//! Computes `Full` / `Moderate` / `Throttled` / `Deferred` modes from active OLTP
//! concurrency, EWMA/base scan latency spike ratio, and DDL/foreground lock yields,
//! plus tier-starvation preemption and 120s cold-pass pacing.

use crate::types::PacerTier;
use sift_shm::Oid;

/// Slow baseline floor (1 ms): faster scans never trigger a latency spike.
pub const LAT_FLOOR_US: u64 = 1_000;
/// Under a sustained `Throttled` spell, let one cold (P2/P3) step start per 120 s.
pub const DEFER_CAP_US: i64 = 120 * 1_000_000;
/// Duration a lock yield keeps a relation/DB throttled (2 s).
pub const LOCK_YIELD_US: i64 = 2 * 1_000_000;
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

/// Snapshot exposed to diagnostic views (`SiftPacerSnapshot`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PacerSnapshot {
    pub active_oltp: u32,
    pub mode: PacerMode,
    pub delay_ms: i32,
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

/// Stateful per-database/cluster adaptive pacer tracker.
///
/// Tracks EWMA/base foreground scan latency, recent lock yields, tier starvation
/// timestamps for higher-tier preemption, and the 120s cold-pass throttle spell.
#[derive(Clone, Debug)]
pub struct PacerState {
    cpu_slots: u32,
    base_delay_ms: i32,
    naptime_us: i64,
    lat_ewma_us: u64,
    lat_base_us: u64,
    last_fg_ts: i64,
    active_oltp: u32,
    lock_yield_ts: i64,
    lock_yield_rel: Oid,
    deferred_since: i64,
    defer_until: i64,
    starved_at: [i64; PacerTier::COUNT],
    last_mode: PacerMode,
    last_share_pm: i32,
}

impl PacerState {
    pub fn new(total_cores: u32, base_delay_ms: i32, naptime_ms: u32) -> Self {
        Self {
            cpu_slots: effective_cpu_slots(total_cores),
            base_delay_ms: base_delay_ms.max(0),
            naptime_us: i64::from(naptime_ms.max(1)) * 1_000,
            lat_ewma_us: 0,
            lat_base_us: 0,
            last_fg_ts: 0,
            active_oltp: 0,
            lock_yield_ts: 0,
            lock_yield_rel: 0,
            deferred_since: 0,
            defer_until: 0,
            starved_at: [0; PacerTier::COUNT],
            last_mode: PacerMode::Full,
            last_share_pm: 0,
        }
    }

    /// Record a foreground scan/operation duration in microseconds, updating fast
    /// (1/16) and slow (1/256) exponential moving averages.
    pub fn record_foreground(&mut self, duration_us: u64, now_us: i64) {
        if self.lat_base_us == 0 {
            self.lat_ewma_us = duration_us;
            self.lat_base_us = duration_us.max(LAT_FLOOR_US);
        } else {
            self.lat_ewma_us = (self.lat_ewma_us * 15 + duration_us) / 16;
            self.lat_base_us = ((self.lat_base_us * 255 + duration_us) / 256).max(LAT_FLOOR_US);
        }
        self.last_fg_ts = now_us;
    }

    /// Record a foreground lock yield on `rel` at `now_us`.
    pub fn note_lock_yield(&mut self, rel: Oid, now_us: i64) {
        self.lock_yield_rel = rel;
        self.lock_yield_ts = now_us;
    }

    /// Update the observed number of active OLTP backends and re-evaluate the decision.
    pub fn sample(&mut self, active_oltp: u32, now_us: i64) -> PaceDecision {
        self.active_oltp = active_oltp;
        self.decay_if_idle(now_us);

        let lock_yields = u32::from(
            self.lock_yield_ts > 0 && now_us.saturating_sub(self.lock_yield_ts) < LOCK_YIELD_US,
        );
        let load = PaceLoad {
            active_oltp: self.active_oltp,
            cpu_slots: self.cpu_slots,
            lat_ewma_us: self.lat_ewma_us,
            lat_base_us: self.lat_base_us,
            lock_yields,
        };
        let mut decision = decide(load);

        if decision.mode == PacerMode::Throttled {
            if self.deferred_since == 0 {
                self.deferred_since = now_us;
                self.defer_until = now_us.saturating_add(DEFER_CAP_US);
            }
            if now_us < self.defer_until {
                decision.mode = PacerMode::Deferred;
            }
        } else {
            self.deferred_since = 0;
            self.defer_until = 0;
        }
        self.last_mode = decision.mode;
        self.last_share_pm = decision.share_pm;
        decision
    }

    fn decay_if_idle(&mut self, now_us: i64) {
        if self.last_fg_ts == 0 {
            return;
        }
        let silent = now_us.saturating_sub(self.last_fg_ts);
        let threshold = if self.active_oltp == 0 {
            FG_QUIET_US
        } else {
            FG_IDLE_US
        };
        if silent >= threshold {
            self.lat_ewma_us = self.lat_base_us;
        }
    }

    /// Check whether a cold (`P2`/`P3`) step must defer at `now_us`.
    ///
    /// During a sustained throttled spell, admits one cold step every `DEFER_CAP_US`
    /// (120 s) by advancing `defer_until`.
    pub fn should_defer_cold(&mut self, tier: PacerTier, now_us: i64) -> bool {
        if !tier.is_cold() {
            return false;
        }
        if !matches!(self.last_mode, PacerMode::Throttled | PacerMode::Deferred) {
            return false;
        }
        if self.defer_until > 0 && now_us >= self.defer_until {
            // Grant one cold pass for this spell and push the next pass 120s out.
            self.defer_until = now_us.saturating_add(DEFER_CAP_US);
            return false;
        }
        true
    }

    /// Read-only check if cold work may start without consuming the 120s cold pass.
    pub fn cold_ready(&self, tier: PacerTier, now_us: i64) -> bool {
        if !tier.is_cold() {
            return true;
        }
        if !matches!(self.last_mode, PacerMode::Throttled | PacerMode::Deferred) {
            return true;
        }
        self.defer_until > 0 && now_us >= self.defer_until
    }

    /// Note that a request of `tier` found no free worker at `now_us`.
    pub fn note_starved(&mut self, tier: PacerTier, now_us: i64) {
        self.starved_at[tier.index()] = now_us;
    }

    /// Clear starvation mark for `tier` once no queued work of `tier` remains.
    pub fn clear_starved(&mut self, tier: PacerTier) {
        self.starved_at[tier.index()] = 0;
    }

    /// True if a worker executing `tier` should yield after its current step because
    /// a strictly higher-priority tier (`< tier`) starved within the last `naptime`.
    pub fn should_yield(&self, tier: PacerTier, now_us: i64) -> bool {
        for higher in 0..tier.index() {
            let ts = self.starved_at[higher];
            if ts > 0 && now_us.saturating_sub(ts) < self.naptime_us {
                return true;
            }
        }
        false
    }

    /// Current effective delay in ms for `tier`.
    pub fn tier_delay_ms(&self, tier: PacerTier) -> Option<i32> {
        delay_ms(
            PaceDecision {
                mode: self.last_mode,
                share_pm: self.last_share_pm,
            },
            tier,
            self.base_delay_ms,
        )
    }

    /// Diagnostic snapshot of current pacer state.
    pub fn snapshot(&self) -> PacerSnapshot {
        let p1_delay = self.tier_delay_ms(PacerTier::P1).unwrap_or(0);
        PacerSnapshot {
            active_oltp: self.active_oltp,
            mode: self.last_mode,
            delay_ms: p1_delay,
        }
    }

    #[inline]
    pub const fn lat_ewma_us(&self) -> u64 {
        self.lat_ewma_us
    }

    #[inline]
    pub const fn lat_base_us(&self) -> u64 {
        self.lat_base_us
    }

    #[inline]
    pub const fn last_lock_yield_rel(&self) -> Oid {
        self.lock_yield_rel
    }
}
