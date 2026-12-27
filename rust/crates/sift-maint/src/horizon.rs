//! 8-slot `Seqlock` Standby Horizon Ring (`src/core/maint/pace.c`).
//!
//! Records samples of the primary's `GetOldestNonRemovableTransactionId` every 15s
//! and returns a horizon lagged by at least 60s so hot standbys without
//! `hot_standby_feedback` avoid recovery conflicts, unless bypassed by `urgent_freeze`
//! or table wraparound emergency.

pub const HORIZON_RING_SLOTS: usize = 8;
pub const HORIZON_SAMPLE_SECS: i64 = 15;
pub const STANDBY_SAFE_LAG_SECS: i64 = 60;

/// True when a table's `relfrozenxid` is past half of `autovacuum_freeze_max_age`
/// (matching `sift_horizon_wraparound_urgent`).
#[inline]
pub const fn wraparound_urgent(next_xid: u32, oldest_xid: u32, freeze_max_age: u32) -> bool {
    use sift_abi::pg::FIRST_NORMAL_XID;
    oldest_xid >= FIRST_NORMAL_XID && next_xid.wrapping_sub(oldest_xid) > freeze_max_age / 2
}
