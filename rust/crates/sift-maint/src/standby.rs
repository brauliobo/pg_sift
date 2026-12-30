//! Physical standby WAL sender inspection and lag thresholds (`src/core/maint/standby.c`).

/// Standby replay lag threshold that slows maintenance pacing (16 MiB).
pub const STANDBY_SLOW_LAG: u64 = 16 << 20;
/// Standby replay lag threshold that defers tail-shrink / cold maintenance (64 MiB).
pub const STANDBY_DEFER_LAG: u64 = 64 << 20;

/// WAL sender replication kind.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ReplicationKind {
    Physical,
    Logical,
}

/// WAL sender connection state.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum WalSenderState {
    Startup,
    Backup,
    Catchup,
    Streaming,
    Stopping,
}

/// Snapshot of one `WalSnd` slot extracted under its spinlock in `host_pg`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct WalSenderSample {
    pub pid: i32,
    pub kind: ReplicationKind,
    pub state: WalSenderState,
    pub sync_priority: i32,
    /// Last applied LSN (`0` = `InvalidXLogRecPtr`).
    pub apply_lsn: u64,
    /// Last written LSN.
    pub write_lsn: u64,
    /// Last flushed LSN.
    pub flush_lsn: u64,
}

impl WalSenderSample {
    /// True if this sender is an active physical replication stream (`sift_standby_sender_active`).
    #[inline]
    pub(crate) const fn is_active_physical(&self) -> bool {
        self.pid != 0
            && matches!(self.kind, ReplicationKind::Physical)
            && matches!(
                self.state,
                WalSenderState::Catchup | WalSenderState::Streaming
            )
    }

    /// True if this sender actually replays WAL rather than being a receive-only
    /// `pg_receivewal` stream (`apply == 0 && max(write, flush) != 0`).
    #[inline]
    pub(crate) const fn replays_wal(&self) -> bool {
        let received = if self.write_lsn > self.flush_lsn {
            self.write_lsn
        } else {
            self.flush_lsn
        };
        !(self.apply_lsn == 0 && received != 0)
    }
}

/// Aggregated physical standby lag status.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct StandbyStatus {
    pub active_replaying: usize,
    pub max_lag_bytes: u64,
    pub replay_floor_lsn: u64,
    pub should_slow: bool,
    pub should_defer: bool,
}

/// Evaluate physical standby senders against primary `insert_lsn` (`standby_scan`).
pub fn evaluate_senders(
    insert_lsn: u64,
    senders: &[WalSenderSample],
    sync_only: bool,
) -> StandbyStatus {
    let mut active_replaying = 0usize;
    let mut max_lag_bytes = 0u64;
    let mut replay_floor_lsn = u64::MAX;

    for s in senders {
        if !s.is_active_physical() {
            continue;
        }
        if sync_only && s.sync_priority <= 0 {
            continue;
        }
        if !s.replays_wal() {
            continue;
        }
        active_replaying += 1;
        if s.apply_lsn < replay_floor_lsn {
            replay_floor_lsn = s.apply_lsn;
        }
        if s.apply_lsn != 0 && s.apply_lsn < insert_lsn {
            let lag = insert_lsn - s.apply_lsn;
            if lag > max_lag_bytes {
                max_lag_bytes = lag;
            }
        }
    }

    StandbyStatus {
        active_replaying,
        max_lag_bytes,
        replay_floor_lsn,
        should_slow: active_replaying > 0 && max_lag_bytes >= STANDBY_SLOW_LAG,
        should_defer: active_replaying > 0 && max_lag_bytes >= STANDBY_DEFER_LAG,
    }
}

/// True when `sift.standby_conflicts` is enabled and a replaying standby lags
/// at or above `STANDBY_DEFER_LAG` (64 MiB), deferring tail shrink (`sift_maint_standby_blocks_tail`).
#[inline]
pub const fn blocks_tail(standby_conflicts: bool, status: StandbyStatus) -> bool {
    standby_conflicts && status.should_defer
}

/// Hysteresis threshold for resuming after standby lag deferral (32 MiB).
pub const STANDBY_DRAIN_LAG: u64 = STANDBY_DEFER_LAG / 2;

/// True when standby replay lag has dropped below the hysteresis threshold (`STANDBY_DEFER_LAG / 2`).
#[inline]
pub const fn standby_lag_drained(lag_bytes: u64) -> bool {
    lag_bytes < STANDBY_DRAIN_LAG
}
