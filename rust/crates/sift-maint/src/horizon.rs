//! 8-slot `Seqlock` Standby Horizon Ring (`src/core/maint/pace.c`).
//!
//! Records samples of the primary's `GetOldestNonRemovableTransactionId` every 15s
//! and returns a horizon lagged by at least 60s so hot standbys without
//! `hot_standby_feedback` avoid recovery conflicts, unless bypassed by `urgent_freeze`
//! or table wraparound emergency.

use sift_shm::Seqlock;

pub const HORIZON_RING_SLOTS: usize = 8;
pub const HORIZON_SAMPLE_SECS: i64 = 15;
pub const STANDBY_SAFE_LAG_SECS: i64 = 60;

const SAMPLE_INTERVAL_US: i64 = HORIZON_SAMPLE_SECS * 1_000_000;
const SAFE_LAG_US: i64 = STANDBY_SAFE_LAG_SECS * 1_000_000;

/// One timestamped horizon sample (`SiftHorizonSample`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct HorizonSample {
    /// Timestamp in microseconds (`0` = never written).
    pub ts_us: i64,
    /// Monotonic 64-bit full transaction ID (`FullTransactionId`).
    pub horizon: u64,
}

#[derive(Copy, Clone, Debug)]
struct HorizonRingData {
    head: u32,
    slots: [HorizonSample; HORIZON_RING_SLOTS],
}

impl Default for HorizonRingData {
    fn default() -> Self {
        Self {
            head: 0,
            slots: [HorizonSample::default(); HORIZON_RING_SLOTS],
        }
    }
}

/// 8-slot lock-free seqlock ring holding lagged visibility horizons (`SiftStandbyHorizon`).
#[derive(Debug)]
pub struct StandbyHorizonRing {
    inner: Seqlock<HorizonRingData>,
}

impl StandbyHorizonRing {
    pub const fn new() -> Self {
        Self {
            inner: Seqlock::new(HorizonRingData {
                head: 0,
                slots: [HorizonSample {
                    ts_us: 0,
                    horizon: 0,
                }; HORIZON_RING_SLOTS],
            }),
        }
    }

    /// Record `raw_horizon` at `now_us` if the ring is empty or at least
    /// `HORIZON_SAMPLE_SECS` (15s) have elapsed since the previous sample.
    ///
    /// Returns `true` if a new sample was written, `false` if too soon or contended.
    pub fn record(&self, now_us: i64, raw_horizon: u64) -> bool {
        self.inner.try_update(|data| {
            if data.head > 0 {
                let last_idx = ((data.head - 1) as usize) % HORIZON_RING_SLOTS;
                if now_us.saturating_sub(data.slots[last_idx].ts_us) < SAMPLE_INTERVAL_US {
                    return false;
                }
            }
            let idx = (data.head as usize) % HORIZON_RING_SLOTS;
            data.slots[idx] = HorizonSample {
                ts_us: now_us,
                horizon: raw_horizon,
            };
            data.head = data.head.wrapping_add(1);
            true
        })
    }

    /// Return the newest sample that is at least `STANDBY_SAFE_LAG_SECS` (60s) old,
    /// or the oldest recorded sample while the ring has less than 60s of history,
    /// or `raw_horizon` if empty — never exceeding `raw_horizon`.
    pub fn lagged(&self, now_us: i64, raw_horizon: u64) -> u64 {
        let Some(data) = self.inner.try_read_copy(1000) else {
            return raw_horizon;
        };
        let mut best: Option<HorizonSample> = None;
        let mut oldest: Option<HorizonSample> = None;

        for s in data.slots {
            if s.ts_us == 0 {
                continue;
            }
            if oldest.is_none_or(|o| s.ts_us < o.ts_us) {
                oldest = Some(s);
            }
            if now_us.saturating_sub(s.ts_us) >= SAFE_LAG_US
                && best.is_none_or(|b| s.ts_us > b.ts_us)
            {
                best = Some(s);
            }
        }
        let Some(chosen) = best.or(oldest) else {
            return raw_horizon;
        };
        chosen.horizon.min(raw_horizon)
    }

    /// Full standby-safe horizon decision matching `sift_standby_safe_horizon`.
    ///
    /// Records `raw_horizon`, then returns `raw_horizon` immediately if standby
    /// protection is inactive, `urgent_freeze` is set, no physical standby streams,
    /// or the table is near wraparound; otherwise returns [`Self::lagged`].
    #[allow(clippy::too_many_arguments)]
    pub fn safe_horizon(
        &self,
        now_us: i64,
        raw_horizon: u64,
        standby_info_active: bool,
        standby_conflicts_on: bool,
        standby_streaming: bool,
        urgent_freeze: bool,
        table_near_wraparound: bool,
    ) -> u64 {
        let _ = self.record(now_us, raw_horizon);
        if !standby_info_active
            || !standby_conflicts_on
            || urgent_freeze
            || !standby_streaming
            || table_near_wraparound
        {
            return raw_horizon;
        }
        self.lagged(now_us, raw_horizon)
    }

    /// Number of samples ever recorded.
    pub fn sample_count(&self) -> u32 {
        self.inner.read_copy().head
    }
}

impl Default for StandbyHorizonRing {
    fn default() -> Self {
        Self::new()
    }
}

/// True when a table's `relfrozenxid` is past half of `autovacuum_freeze_max_age`
/// (matching `sift_horizon_wraparound_urgent`).
#[inline]
pub const fn wraparound_urgent(next_xid: u32, oldest_xid: u32, freeze_max_age: u32) -> bool {
    use sift_abi::pg::FIRST_NORMAL_XID;
    oldest_xid >= FIRST_NORMAL_XID && next_xid.wrapping_sub(oldest_xid) > freeze_max_age / 2
}
