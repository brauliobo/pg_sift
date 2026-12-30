use core::sync::atomic::{AtomicU64, Ordering};
use sift_maint::progress_abi_types::{CProgressRow, CProgressSample};
use sift_maint::progress_consts::{
    PROGRESS_COMPLETE, PROGRESS_MISSING, PROGRESS_OVERFLOW, PROGRESS_PARTIAL,
};
use sift_maint::progress_snapshot::{count_workers, snapshot_slot};

#[test]
fn snapshot_accepts_only_stable_current_rows() {
    let version = AtomicU64::new(0);
    let loss = AtomicU64::new(0);
    let mut row = CProgressRow::default();
    row.handle.epoch = 7;
    assert!(snapshot_slot(&version, &loss, 7, || None).is_none());
    assert!(snapshot_slot(&version, &loss, 8, || Some(row)).is_none());
    let saved = snapshot_slot(&version, &loss, 7, || {
        let mut copy = row;
        copy.seq = version.load(Ordering::Relaxed);
        version.store(2, Ordering::Relaxed);
        Some(copy)
    });
    assert_eq!(saved.map(|r| r.seq), Some(2));
    assert_eq!(loss.load(Ordering::Relaxed), 0);
}

#[test]
fn busy_or_changing_slots_lose_one_checkpoint_per_visit() {
    let version = AtomicU64::new(1);
    let loss = AtomicU64::new(0);
    let row = CProgressRow::default();
    assert!(snapshot_slot(&version, &loss, 0, || Some(row)).is_none());
    assert_eq!(loss.load(Ordering::Relaxed), 1);
    version.store(2, Ordering::Relaxed);
    assert!(
        snapshot_slot(&version, &loss, 0, || {
            version.fetch_add(2, Ordering::Relaxed);
            Some(row)
        })
        .is_none()
    );
    assert_eq!(loss.load(Ordering::Relaxed), 2);
}

#[test]
fn worker_counts_exclude_leader_and_preserve_prior_loss() {
    let mut row = CProgressRow {
        launched: 2,
        ..Default::default()
    };
    row.participants[0].pid = 1;
    row.participants[1].pid = 2;
    row.participants[1].state = PROGRESS_COMPLETE;
    row.participants[2].pid = 3;
    for (local, loss, expected) in [
        (false, 0, PROGRESS_PARTIAL),
        (true, 0, PROGRESS_MISSING),
        (true, PROGRESS_OVERFLOW, PROGRESS_OVERFLOW),
    ] {
        let mut sum = CProgressSample {
            loss,
            ..Default::default()
        };
        assert_eq!(count_workers(&row, local, &mut sum), (2, 1));
        assert_eq!(sum.loss, expected);
    }
    row.participants[2].state = PROGRESS_COMPLETE;
    let mut sum = CProgressSample::default();
    assert_eq!(count_workers(&row, false, &mut sum), (2, 2));
    assert_eq!(sum.loss, 0);
}
