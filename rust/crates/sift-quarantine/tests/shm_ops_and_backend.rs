//! Unit tests for `sift_quarantine::shm_ops`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_quarantine::shm_ops::{
    QUAR_ASKS, QuarBackendState, QuarSlot, audit_active_slice, collect_rows_slices,
    local_find_reason, local_has_confirmed, local_is_persisted, quarantine_cost_estimate,
    reap_local_slice, shm_alloc_slot, shm_find, shm_unindex, slot_for_slice, spill_has,
    spill_try_add, spill_try_del, take_entry_slot,
};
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

#[test]
fn backend_state_merge_reap_and_cost() {
    let mut local = [TestSlot::default(); QUAR_LOCAL];
    let mut incoming = slot(5, 7, 100, false, false);
    let mut changed = false;
    // Recovery sighting stays unconfirmed.
    assert!(!take_entry_slot(
        &mut local[0],
        &mut incoming,
        true,
        &mut changed
    ));
    assert!(!local_has_confirmed(&local, QuarKey::new(5, 1663, 7)));

    // Primary sighting confirms it and preserves reason.
    let mut incoming2 = slot(5, 7, 110, true, false);
    assert!(take_entry_slot(
        &mut local[0],
        &mut incoming2,
        false,
        &mut changed
    ));
    assert!(local_has_confirmed(&local, QuarKey::new(5, 1663, 7)));
    assert!(local_is_persisted(&local, QuarKey::new(5, 1663, 7)));
    assert_eq!(
        &local_find_reason(&local, QuarKey::new(5, 1663, 7)).unwrap()[..3],
        b"bad"
    );
    assert_eq!(
        slot_for_slice(&local, QuarKey::new(5, 1663, 7), true),
        Some(0)
    );

    let gone = [slot(5, 7, 110, false, true)];
    reap_local_slice(&mut local, &gone);
    assert!(!local_has_confirmed(&local, QuarKey::new(5, 1663, 7)));

    let mut st = QuarBackendState::new();
    st.note_damage(12345);
    assert!(st.is_damaged(12345));
    assert!(!st.is_damaged(999));
    assert!(st.consume_damage_caught(12345));
    assert!(!st.consume_damage_caught(12345));

    for i in 0..(QUAR_ASKS as u32 + 2) {
        let added = st.enqueue_ask(i + 1, QuarKey::new(5, 1663, i), format!("idx_{i}"));
        assert_eq!(added, (i as usize) < QUAR_ASKS);
    }
    assert!(!st.enqueue_ask(1, QuarKey::new(5, 1663, 0), "dup".to_owned()));
    assert_eq!(st.ask_count(), QUAR_ASKS);
    assert_eq!(st.drain_asks().len(), QUAR_ASKS);
    assert_eq!(st.ask_count(), 0);

    st.persisting = true;
    assert!(!st.enqueue_ask(99, QuarKey::new(5, 1663, 99), "x".to_owned()));

    let (startup, total, sel, corr, pages) = quarantine_cost_estimate(0.0);
    assert_eq!(
        (startup, total, sel, corr, pages),
        (1e30, 1e30, 1.0, 0.0, 1.0)
    );
}
