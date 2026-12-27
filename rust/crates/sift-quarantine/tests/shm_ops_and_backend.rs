//! Unit tests for `sift_quarantine::shm_ops`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_quarantine::shm::QUAR_ASKS;
use sift_quarantine::shm::QuarBackendState;
use sift_quarantine::shm::QuarSlot;
use sift_quarantine::shm::audit_active_slice;
use sift_quarantine::shm::collect_rows_slices;
use sift_quarantine::shm::local_find_reason;
use sift_quarantine::shm::local_has_confirmed;
use sift_quarantine::shm::local_is_persisted;
use sift_quarantine::shm::quarantine_cost_estimate;
use sift_quarantine::shm::reap_local_slice;
use sift_quarantine::shm::shm_alloc_slot;
use sift_quarantine::shm::shm_find;
use sift_quarantine::shm::shm_unindex;
use sift_quarantine::shm::slot_for_slice;
use sift_quarantine::shm::spill_has;
use sift_quarantine::shm::spill_try_add;
use sift_quarantine::shm::spill_try_del;
use sift_quarantine::shm::take_entry_slot;
use sift_quarantine::types::{QUAR_HASH_SLOTS, QUAR_LOCAL, QUAR_SPILL, QuarEntry, QuarKey};

#[derive(Copy, Clone, Debug)]
struct TestSlot {
    used: bool,
    confirmed: bool,
    persisted: bool,
    unflaggable: bool,
    file: QuarKey,
    index_oid: u32,
    detected_at: i64,
    sqlerrcode: i32,
    reason: [u8; 64],
    detections: u32,
    skipped_writes: u64,
    skipped_vacuums: u64,
    refused_scans: u64,
}

impl Default for TestSlot {
    fn default() -> Self {
        Self {
            used: false,
            confirmed: false,
            persisted: false,
            unflaggable: false,
            file: QuarKey::default(),
            index_oid: 0,
            detected_at: 0,
            sqlerrcode: 0,
            reason: [0u8; 64],
            detections: 0,
            skipped_writes: 0,
            skipped_vacuums: 0,
            refused_scans: 0,
        }
    }
}

impl QuarSlot for TestSlot {
    fn is_used(&self) -> bool {
        self.used
    }
    fn is_confirmed(&self) -> bool {
        self.confirmed
    }
    fn set_confirmed(&mut self, v: bool) {
        self.confirmed = v;
    }
    fn is_persisted(&self) -> bool {
        self.persisted
    }
    fn set_persisted(&mut self, v: bool) {
        self.persisted = v;
    }
    fn is_unflaggable(&self) -> bool {
        self.unflaggable
    }
    fn key(&self) -> QuarKey {
        self.file
    }
    fn index_oid(&self) -> u32 {
        self.index_oid
    }
    fn detected_at(&self) -> i64 {
        self.detected_at
    }
    fn sqlerrcode(&self) -> i32 {
        self.sqlerrcode
    }
    fn set_sqlerrcode(&mut self, v: i32) {
        self.sqlerrcode = v;
    }
    fn reason_bytes(&self) -> &[u8] {
        &self.reason
    }
    fn set_reason_from(&mut self, other: &Self) {
        self.reason = other.reason;
    }
    fn detections(&self) -> u32 {
        self.detections
    }
    fn set_detections(&mut self, v: u32) {
        self.detections = v;
    }
    fn skipped_writes(&self) -> u64 {
        self.skipped_writes
    }
    fn set_skipped_writes(&mut self, v: u64) {
        self.skipped_writes = v;
    }
    fn skipped_vacuums(&self) -> u64 {
        self.skipped_vacuums
    }
    fn set_skipped_vacuums(&mut self, v: u64) {
        self.skipped_vacuums = v;
    }
    fn refused_scans(&self) -> u64 {
        self.refused_scans
    }
    fn set_refused_scans(&mut self, v: u64) {
        self.refused_scans = v;
    }
    fn as_fsm_entry(&self) -> QuarEntry {
        QuarEntry {
            used: self.used,
            confirmed: self.confirmed,
            persisted: self.persisted,
            unflaggable: self.unflaggable,
            file: self.file,
            index_oid: self.index_oid,
            detected_at: self.detected_at,
            asked_at: 0,
            sqlerrcode: self.sqlerrcode,
            reason: String::new(),
            detections: self.detections,
            skipped_writes: self.skipped_writes,
            skipped_vacuums: self.skipped_vacuums,
            refused_scans: self.refused_scans,
        }
    }
}

fn slot(db: u32, rel: u32, ts: i64, persisted: bool, confirmed: bool) -> TestSlot {
    let mut s = TestSlot {
        used: true,
        confirmed,
        persisted,
        file: QuarKey::new(db, 1663, rel),
        index_oid: rel + 100,
        detected_at: ts,
        detections: 1,
        ..TestSlot::default()
    };
    s.reason[..3].copy_from_slice(b"bad");
    s
}

#[test]
fn shm_open_addressing_eviction_spill_and_audit() {
    let mut index = vec![0u16; QUAR_HASH_SLOTS];
    let mut entries = vec![TestSlot::default(); 8];
    let mut nused = 0u16;

    let k1 = QuarKey::new(5, 1663, 1);
    let k2 = QuarKey::new(5, 1663, 2);
    let k3 = QuarKey::new(9, 1663, 3);

    let i1 = shm_alloc_slot(&mut index, &entries, &mut nused, 2, k1).unwrap();
    entries[i1] = slot(5, 1, 10, false, true);
    let i2 = shm_alloc_slot(&mut index, &entries, &mut nused, 2, k2).unwrap();
    entries[i2] = slot(5, 2, 20, false, true);
    // Table is full and neither entry is persisted: eviction refused.
    assert!(shm_alloc_slot(&mut index, &entries, &mut nused, 2, k3).is_none());

    // Mark k1 persisted; k3 can now evict k1.
    entries[i1].persisted = true;
    let i3 = shm_alloc_slot(&mut index, &entries, &mut nused, 2, k3).unwrap();
    assert_eq!(i3, i1);
    entries[i3] = slot(9, 3, 30, false, true);
    assert_eq!(shm_find(&index, &entries, usize::from(nused), 2, k1), None);
    assert_eq!(
        shm_find(&index, &entries, usize::from(nused), 2, k2),
        Some(i2)
    );
    assert_eq!(
        shm_find(&index, &entries, usize::from(nused), 2, k3),
        Some(i3)
    );

    // Collect rows & active audit.
    let mut copy = [TestSlot::default(); 4];
    let mut foreign = [TestSlot::default(); 4];
    let mut spill = [QuarKey::default(); QUAR_SPILL];
    assert_eq!(spill_try_add(&mut spill, 0, k1), Some(1));
    assert_eq!(spill_try_add(&mut spill, 1, k1), None);
    assert!(spill_has(&spill[..1], k1));

    let mut spill_out = [QuarKey::default(); QUAR_SPILL];
    let (n, nf, ns) = collect_rows_slices(
        Some(&entries[..usize::from(nused)]),
        Some(&spill[..1]),
        None,
        5,
        &mut copy,
        Some(&mut foreign),
        Some(&mut spill_out),
    );
    assert_eq!((n, nf, ns), (1, 1, 1));
    assert_eq!(copy[0].file, k2);
    assert_eq!(foreign[0].file, k3);
    assert_eq!(spill_out[0], k1);

    let audit = audit_active_slice(&entries[..usize::from(nused)], 5, 2);
    assert_eq!(audit.here, 1);
    assert_eq!(audit.all, 2);
    assert!(audit.matches_atomic);

    assert_eq!(spill_try_del(&mut spill, 1, k1), Some(0));
    shm_unindex(&mut index, &entries, k2);
    assert_eq!(shm_find(&index, &entries, usize::from(nused), 2, k2), None);
}
