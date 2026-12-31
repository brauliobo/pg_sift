//! The shared table of damaged indexes.

use core::sync::atomic::Ordering::Relaxed;
use std::collections::BTreeSet;

use sift_quarantine::c_entry::{C_QUAR_REASON_LEN, CQuarEntry, CQuarKey};
use sift_quarantine::table::{QuarCounters, QuarTable};
use sift_quarantine::{QUAR_ASK_RETRY_US, QUAR_SPILL};

const LIMIT: i32 = 1024;

fn key(rel: u32) -> CQuarKey {
    CQuarKey { db: 5, spc: 1663, rel }
}

fn damaged(rel: u32) -> CQuarEntry {
    CQuarEntry { detections: 1, ..CQuarEntry::confirmed(key(rel), rel + 1, i64::from(rel)) }
}

#[test]
fn publishing_moves_the_counts_and_puts_the_index_out_of_service() {
    let (mut table, counters) = (Box::<QuarTable>::default(), QuarCounters::default());
    let mut local = [damaged(1), CQuarEntry::default()];
    assert!(counters.is_empty());
    assert!(!table.publish(&mut local, false, LIMIT, &counters));
    assert_eq!((counters.active.load(Relaxed), counters.generation.load(Relaxed)), (1, 1));
    assert_eq!(table.find(key(1), LIMIT).map(|entry| (entry.confirmed, entry.detections)), Some((true, 1)));
    assert_eq!(local[0].detections, 0);
    assert!(!table.publish(&mut local, false, LIMIT, &counters));
    assert_eq!(counters.generation.load(Relaxed), 1);
}

#[test]
fn an_index_without_room_is_spilled_until_there_is_room() {
    let (mut table, counters) = (Box::<QuarTable>::default(), QuarCounters::default());
    assert!(!table.publish(&mut [damaged(1)], false, 1, &counters));
    let mut second = [damaged(2)];
    assert!(table.publish(&mut second, false, 1, &counters));
    assert!(table.is_spilled(key(2)) && table.find(key(2), 1).is_none());
    assert_eq!((counters.overflowed.load(Relaxed), counters.spilled.load(Relaxed)), (1, 1));
    assert_eq!(second[0].detections, 1);
    assert!(table.needs_mark(key(2), 0, 1));
    assert_eq!(table.out_of_service(1).collect::<BTreeSet<_>>(), BTreeSet::from([key(1), key(2)]));
    assert!(!table.publish(&mut second, false, 2, &counters));
    assert!(!table.is_spilled(key(2)) && table.find(key(2), 2).is_some());
    assert_eq!(counters.spilled.load(Relaxed), 0);
}

#[test]
fn a_mark_is_asked_for_again_only_after_the_delay() {
    let (mut table, counters) = (Box::<QuarTable>::default(), QuarCounters::default());
    table.publish(&mut [damaged(1), damaged(2)], false, LIMIT, &counters);
    assert!(table.ask_mark(key(1), 1_000_000, LIMIT));
    assert!(!table.ask_mark(key(1), 1_000_000 + QUAR_ASK_RETRY_US - 1, LIMIT));
    assert!(table.ask_mark(key(1), 1_000_000 + QUAR_ASK_RETRY_US, LIMIT));
    let mut reason = [0; C_QUAR_REASON_LEN];
    reason[..3].copy_from_slice(b"bad");
    table.mark_persisted((key(1), 2), 0, Some((7, &reason)), LIMIT, &counters);
    table.mark_unflaggable(key(2), LIMIT);
    assert!(!table.needs_mark(key(1), i64::MAX, LIMIT) && !table.needs_mark(key(2), i64::MAX, LIMIT));
    assert_eq!(table.find(key(1), LIMIT).map(|entry| (entry.sqlerrcode, entry.reason)), Some((7, reason)));
}

#[test]
fn any_order_of_changes_keeps_the_table_and_its_counters_together() {
    let (mut table, counters) = (Box::<QuarTable>::default(), QuarCounters::default());
    let (mut out, mut seed) = (BTreeSet::new(), 0x9e37_79b9_u32);
    let mut next = |below: u32| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed % below
    };
    for _ in 0..20_000 {
        let rel = next(700) + 1;
        let before = counters.generation.load(Relaxed);
        let changed = match next(3) {
            0 => {
                table.reap(&[damaged(rel)], &counters);
                out.remove(&key(rel))
            }
            1 => {
                table.mark_persisted((key(rel), rel + 1), 0, None, LIMIT, &counters);
                out.insert(key(rel))
            }
            _ => {
                assert!(!table.publish(&mut [damaged(rel)], false, LIMIT, &counters));
                out.insert(key(rel))
            }
        };
        assert_eq!(counters.generation.load(Relaxed) != before, changed);
        assert_eq!(table.find(key(rel), LIMIT).is_some(), out.contains(&key(rel)));
        assert_eq!(counters.active.load(Relaxed) as usize, out.len());
    }
    assert_eq!(table.out_of_service(LIMIT).collect::<BTreeSet<_>>(), out);
    assert!(table.audit(5, LIMIT, &counters).matches_atomic);
}

#[test]
fn a_full_spill_list_keeps_the_index_with_the_session() {
    let (mut table, counters) = (Box::<QuarTable>::default(), QuarCounters::default());
    table.publish(&mut [damaged(1)], false, 1, &counters);
    for rel in 2..QUAR_SPILL as u32 + 4 {
        assert!(table.publish(&mut [damaged(rel)], false, 1, &counters));
    }
    assert_eq!((table.spilled().len(), counters.spilled.load(Relaxed) as usize), (QUAR_SPILL, QUAR_SPILL));
    table.reap(&[damaged(2)], &counters);
    assert_eq!(table.spilled().len(), QUAR_SPILL - 1);
}
