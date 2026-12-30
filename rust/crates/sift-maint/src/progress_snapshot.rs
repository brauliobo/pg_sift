use crate::progress_abi_types::{CProgressRow, CProgressSample};
use crate::progress_consts::{
    PROGRESS_ATTEMPTS, PROGRESS_COMPLETE, PROGRESS_MISSING, PROGRESS_PARTIAL,
};
use core::sync::atomic::{AtomicU64, Ordering, fence};

pub fn snapshot_slot(
    version: &AtomicU64,
    loss: &AtomicU64,
    epoch: i64,
    read: impl Fn() -> Option<CProgressRow>,
) -> Option<CProgressRow> {
    for _ in 0..PROGRESS_ATTEMPTS {
        let before = version.load(Ordering::Relaxed);
        if (before & 1) != 0 {
            continue;
        }
        fence(Ordering::Acquire);
        let row = read();
        fence(Ordering::Acquire);
        if before == version.load(Ordering::Relaxed) {
            return row.filter(|r| r.handle.epoch == epoch);
        }
    }
    loss.fetch_add(1, Ordering::Relaxed);
    None
}

pub fn count_workers(row: &CProgressRow, local: bool, sum: &mut CProgressSample) -> (i32, i32) {
    let (mut attached, mut finished) = (0, 0);
    for s in &row.participants[1..] {
        if s.pid != 0 {
            attached += 1;
            finished += i32::from(s.state == PROGRESS_COMPLETE);
        }
    }
    if sum.loss == 0 && row.launched != finished {
        sum.loss = if local {
            PROGRESS_MISSING
        } else {
            PROGRESS_PARTIAL
        };
    }
    (attached, finished)
}
