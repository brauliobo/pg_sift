//! What a session notes about damaged indexes before it publishes it.

#![cfg(feature = "host-pg")]

use core::cell::Cell;
use core::ffi::{c_int, c_void};
use sift_pg_core::sys::runtime::quarantine::*;
use sift_quarantine::types::QuarSkip;
use std::sync::Mutex;

static SESSION: Mutex<()> = Mutex::new(());

const REASON: [u8; C_QUAR_REASON_LEN] = {
    let mut reason = [0; C_QUAR_REASON_LEN];
    reason[0] = b'x';
    reason
};

thread_local! {
    static HELD: Cell<u32> = const { Cell::new(0) };
    static TAKEN: Cell<u32> = const { Cell::new(0) };
}

#[unsafe(no_mangle)]
extern "C" fn LWLockInitialize(_lock: *mut c_void, _tranche: c_int) {}

#[unsafe(no_mangle)]
extern "C" fn LWLockAcquire(_lock: *mut c_void, _mode: c_int) -> bool {
    assert_eq!(HELD.replace(1), 0, "the server would wait for ever");
    TAKEN.set(TAKEN.get() + 1);
    true
}

#[unsafe(no_mangle)]
extern "C" fn LWLockRelease(_lock: *mut c_void) {
    assert_eq!(HELD.replace(0), 1);
}

fn shared_table() -> Box<QuarShm> {
    // SAFETY: zeroed memory that only this test uses.
    unsafe {
        let at = std::alloc::alloc_zeroed(std::alloc::Layout::new::<QuarShm>()).cast();
        QuarShm::init(&mut *at, 7);
        Box::from_raw(at)
    }
}

fn key(rel: u32) -> QuarKey {
    QuarKey::new(5, 1663, rel)
}

#[test]
fn damage_read_during_recovery_does_not_take_the_index_out_of_service() {
    let _session = SESSION.lock().unwrap();
    let damage = CQuarEntry { used: true, file: key(1), indexoid: 101, detections: 1, ..CQuarEntry::EMPTY };
    assert!(!QuarState::of(None).local);
    sift_rs_quar_record_local(damage, true);
    assert!(QuarState::of(None).local);
    assert!(!quar_local_confirmed(key(1)));
    sift_rs_quar_record_local(damage, false);
    assert!(quar_local_confirmed(key(1)));
    quar_reap(None, &[damage]);
    assert!(!QuarState::of(None).local);
}

#[test]
fn the_first_skip_of_an_index_takes_its_cause() {
    let _session = SESSION.lock().unwrap();
    assert!(quar_skip_local(key(2), 102, 10, QuarSkip::Write, false));
    quar_describe_local(key(2), 7, REASON);
    assert_eq!(quar_local_reason(key(2)), Some(REASON));
    assert!(!quar_local_persisted(key(2)));
    assert!(!quar_skip_local(key(2), 102, 20, QuarSkip::Scan, true));
    assert!(quar_local_persisted(key(2)));
    let entry = with_quar_local(|local| {
        let entry = local[0];
        assert_eq!((entry.detected_at, entry.sqlerrcode), (10, 7));
        assert_eq!((entry.skipped_writes, entry.skipped_vacuums, entry.refused_scans), (1, 0, 1));
        entry
    });
    assert_eq!(quar_local_reason(key(3)), None);
    quar_reap(None, &[entry]);
}

#[test]
fn a_guard_skips_known_indexes_and_refuses_scans_of_newly_marked_ones() {
    assert_eq!(sift_rs_quar_guard_decision(false, false, 0), 0);
    assert_eq!(sift_rs_quar_guard_decision(true, false, 0), 1);
    assert_eq!(sift_rs_quar_guard_decision(false, true, 2), 2);
}

#[test]
fn an_index_is_warned_about_once_a_minute() {
    assert!(sift_rs_quar_warn_due(777, 100_000_000));
    assert!(!sift_rs_quar_warn_due(777, 130_000_000));
    assert!(sift_rs_quar_warn_due(777, 161_000_000));
}

#[test]
fn a_session_reads_the_shared_table_only_after_a_change() {
    let _session = SESSION.lock().unwrap();
    let table = shared_table();
    let is_out = |rel| {
        let before = TAKEN.get();
        (table.is_out_of_service(key(rel), || 2), TAKEN.get() - before)
    };
    assert_eq!(is_out(1), (false, 0));
    let damage = [1, 2, 3].map(|rel| CQuarEntry { detections: 1, ..CQuarEntry::confirmed(key(rel), rel, 10) });
    damage.into_iter().for_each(|damage| sift_rs_quar_record_local(damage, false));
    table.publish_local(false, 2);
    assert!(sift_rs_quar_unpublished_get(), "the third index found no room");
    assert_eq!([is_out(3), is_out(1), is_out(4)], [(true, 1), (true, 0), (false, 0)]);
    let state = QuarState::of(Some(&table));
    assert!(state.active && state.generation > 1);
    quar_reap(Some(&table), &damage);
    assert_eq!(is_out(1), (false, 0));
    table.publish_local(false, 2);
    assert!(!sift_rs_quar_unpublished_get());
    let state = QuarState::of(Some(&table));
    assert!(!state.local && !state.active);
}
