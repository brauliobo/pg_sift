//! Unit tests for physical standby WAL sender lag evaluation and hysteresis.

use sift_maint::standby::{
    ReplicationKind, STANDBY_DEFER_LAG, WalSenderSample, WalSenderState, blocks_tail, evaluate_senders,
    standby_lag_drained,
};

fn streaming_sender(apply_lsn: u64) -> WalSenderSample {
    WalSenderSample {
        pid: 1001,
        kind: ReplicationKind::Physical,
        state: WalSenderState::Streaming,
        sync_priority: 1,
        apply_lsn,
        write_lsn: apply_lsn,
        flush_lsn: apply_lsn,
    }
}

#[test]
fn evaluate_senders_low_lag_never_blocks_tail() {
    let insert_lsn = 100 << 20;
    let low_lag = [streaming_sender(insert_lsn - (1 << 20))];
    let status = evaluate_senders(insert_lsn, &low_lag, false);
    assert_eq!(status.active_replaying, 1);
    assert_eq!(status.max_lag_bytes, 1 << 20);
    assert!(!status.should_slow);
    assert!(!status.should_defer);
    assert!(!blocks_tail(true, status));

    let just_below_defer = [streaming_sender(insert_lsn - (STANDBY_DEFER_LAG - 1))];
    let status_below = evaluate_senders(insert_lsn, &just_below_defer, false);
    assert!(status_below.should_slow);
    assert!(!status_below.should_defer);
    assert!(!blocks_tail(true, status_below));

    let at_defer = [streaming_sender(insert_lsn - STANDBY_DEFER_LAG)];
    let status_at = evaluate_senders(insert_lsn, &at_defer, false);
    assert!(status_at.should_defer);
    assert!(blocks_tail(true, status_at));
    assert!(!blocks_tail(false, status_at));
}

#[test]
fn standby_lag_hysteresis() {
    let half = STANDBY_DEFER_LAG / 2;
    assert!(standby_lag_drained(0));
    assert!(standby_lag_drained(half - 1));
    assert!(!standby_lag_drained(half));
    assert!(!standby_lag_drained(STANDBY_DEFER_LAG));
}
