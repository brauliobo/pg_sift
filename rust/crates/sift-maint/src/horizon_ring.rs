//! Pure-Rust lock-free standby horizon seqlock ring buffer and WAL-sender
//! standby evaluation mirrors (`#![forbid(unsafe_code)]`).

use crate::horizon::{HORIZON_RING_SLOTS, HORIZON_SAMPLE_SECS, STANDBY_SAFE_LAG_SECS};
use crate::standby::{
    ReplicationKind, WalSenderSample, WalSenderState, blocks_tail, evaluate_senders,
};
use core::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, Ordering};

pub const SAMPLE_INTERVAL_US: i64 = HORIZON_SAMPLE_SECS * 1_000_000;
pub const SAFE_LAG_US: i64 = STANDBY_SAFE_LAG_SECS * 1_000_000;

#[repr(C)]
#[derive(Debug, Default)]
pub struct CHorizonSample {
    pub ts: AtomicI64,
    pub horizon: AtomicU64,
}

#[repr(C)]
#[derive(Debug)]
pub struct CStandbyHorizon {
    pub version: AtomicU32,
    pub head: AtomicU32,
    pub slot: [CHorizonSample; HORIZON_RING_SLOTS],
}

impl Default for CStandbyHorizon {
    fn default() -> Self {
        Self {
            version: AtomicU32::new(0),
            head: AtomicU32::new(0),
            slot: core::array::from_fn(|_| CHorizonSample::default()),
        }
    }
}

pub fn horizon_ring_record(ring: &CStandbyHorizon, now: i64, raw: u64) -> bool {
    let v = ring.version.load(Ordering::Acquire);
    if (v & 1) != 0
        || ring
            .version
            .compare_exchange(v, v.wrapping_add(1), Ordering::Acquire, Ordering::Relaxed)
            .is_err()
    {
        return false;
    }
    let head = ring.head.load(Ordering::Acquire);
    if head > 0 {
        let prev = ((head - 1) as usize) % HORIZON_RING_SLOTS;
        let prev_ts = ring.slot[prev].ts.load(Ordering::Acquire);
        if now.saturating_sub(prev_ts) < SAMPLE_INTERVAL_US {
            ring.version.store(v, Ordering::Release);
            return false;
        }
    }
    let idx = (head as usize) % HORIZON_RING_SLOTS;
    ring.slot[idx].ts.store(now, Ordering::Release);
    ring.slot[idx].horizon.store(raw, Ordering::Release);
    ring.head.store(head.wrapping_add(1), Ordering::Release);
    ring.version.store(v.wrapping_add(2), Ordering::Release);
    true
}

pub fn horizon_ring_lagged(ring: &CStandbyHorizon, now: i64, raw: u64) -> u64 {
    let mut copy = [(0i64, 0u64); HORIZON_RING_SLOTS];
    let mut ok = false;
    for _ in 0..1000 {
        let v = ring.version.load(Ordering::Acquire);
        if (v & 1) != 0 {
            continue;
        }
        let _ = ring.head.load(Ordering::Acquire);
        for (i, dst) in copy.iter_mut().enumerate() {
            dst.0 = ring.slot[i].ts.load(Ordering::Acquire);
            dst.1 = ring.slot[i].horizon.load(Ordering::Acquire);
        }
        if ring.version.load(Ordering::Relaxed) == v {
            ok = true;
            break;
        }
    }
    if !ok {
        return raw;
    }
    let mut best: Option<(i64, u64)> = None;
    let mut oldest: Option<(i64, u64)> = None;
    for (ts, h) in copy {
        if ts == 0 {
            continue;
        }
        if oldest.is_none_or(|(ots, _)| ts < ots) {
            oldest = Some((ts, h));
        }
        if now.saturating_sub(ts) >= SAFE_LAG_US && best.is_none_or(|(bts, _)| ts > bts) {
            best = Some((ts, h));
        }
    }
    let Some((_, h)) = best.or(oldest) else {
        return raw;
    };
    h.min(raw)
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CWalSenderSample {
    pub pid: i32,
    pub is_physical: bool,
    pub is_catchup_or_streaming: bool,
    pub sync_priority: i32,
    pub apply_lsn: u64,
    pub write_lsn: u64,
    pub flush_lsn: u64,
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CStandbyResult {
    pub found: bool,
    pub blocks_tail: bool,
    pub max_lag_bytes: u64,
    pub replay_floor_lsn: u64,
}

pub fn evaluate_standby_c(
    insert_lsn: u64,
    samples: &[CWalSenderSample],
    sync_only: bool,
    standby_conflicts: bool,
) -> CStandbyResult {
    let converted: Vec<WalSenderSample> = samples
        .iter()
        .map(|s| WalSenderSample {
            pid: s.pid,
            kind: if s.is_physical {
                ReplicationKind::Physical
            } else {
                ReplicationKind::Logical
            },
            state: if s.is_catchup_or_streaming {
                WalSenderState::Streaming
            } else {
                WalSenderState::Startup
            },
            sync_priority: s.sync_priority,
            apply_lsn: s.apply_lsn,
            write_lsn: s.write_lsn,
            flush_lsn: s.flush_lsn,
        })
        .collect();
    let status = evaluate_senders(insert_lsn, &converted, sync_only);
    CStandbyResult {
        found: status.active_replaying > 0,
        blocks_tail: blocks_tail(standby_conflicts, status),
        max_lag_bytes: status.max_lag_bytes,
        replay_floor_lsn: status.replay_floor_lsn,
    }
}
