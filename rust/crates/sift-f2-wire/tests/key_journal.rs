#![allow(clippy::unwrap_used, clippy::expect_used)]

//! The key journal over in-memory slot pages: spilling across the 16 slots,
//! reclaiming aborted records, evicting the oldest, trimming, legacy pages and
//! the held records of a transaction.

use std::collections::BTreeSet;
use std::convert::Infallible;

use sift_f2_wire::key_journal::held::{Held, resolve_changes};
use sift_f2_wire::key_journal::read::{self, NoKeys, Totals};
use sift_f2_wire::key_journal::write::{self, Append, Trimmer, Writer};
use sift_f2_wire::key_journal::{
    ADD, CHG, DOM_ENTITY, DOM_UNKEYED, FL_AFTER, FL_BEFORE, LEGACY_CAP, OP_INSERT, OP_UPDATE,
    Pages, SLOTS, Slot, VERSION_LEGACY, Xids, precedes,
};
use sift_f2_wire::page::SIFT_PAGE_PAYLOAD;

const LINEAGE: u64 = 77;
const CAP: usize = LEGACY_CAP - 1;

struct Journal {
    pages: Vec<Vec<u8>>,
    locked: Option<usize>,
    aborted: BTreeSet<u32>,
    stores: usize,
}

fn empty_page(version: u16, lineage: u64) -> Vec<u8> {
    let mut p = vec![0u8; SIFT_PAGE_PAYLOAD];
    p[4..6].copy_from_slice(&version.to_le_bytes());
    p[16..24].copy_from_slice(&lineage.to_le_bytes());
    p
}

impl Journal {
    fn new() -> Self {
        Self {
            pages: (0..SLOTS)
                .map(|_| empty_page(VERSION_LEGACY, LINEAGE))
                .collect(),
            locked: None,
            aborted: BTreeSet::new(),
            stores: 0,
        }
    }

    fn slot(&self, s: usize) -> Slot<&[u8]> {
        Slot(&self.pages[s])
    }

    fn put(&mut self, payload: &[u8]) {
        let s = self.locked.take().expect("a page is locked");
        self.pages[s][..payload.len()].copy_from_slice(payload);
        self.stores += 1;
    }

    fn append(&mut self, run: &[Held]) -> i32 {
        let (mut mask, mut flushed) = (0, 0);
        let mut at = Append {
            lineage: LINEAGE,
            version: VERSION_LEGACY,
            full_mask: &mut mask,
            flushed: &mut flushed,
            probes: 0,
        };
        let start = run[0].xid as usize % SLOTS;
        at.run(self, start, run).unwrap();
        assert_eq!(self.locked, None);
        flushed
    }

    fn push(&mut self, xid: u32, key_base: i64, count: usize) {
        let run: Vec<Held> = (0..count)
            .map(|i| changed(xid, key_base + i as i64))
            .collect();
        assert_eq!(self.append(&run), count as i32);
    }

    fn keys(&mut self, xmin: u32) -> Vec<i64> {
        read::changed_keys(self, LINEAGE, xmin, u32::MAX, false)
            .unwrap()
            .unwrap()
    }

    fn trim(&mut self) -> u32 {
        read::max_trim(self, LINEAGE, 100).unwrap()
    }

    fn vacuum(&mut self, horizon: u32) -> bool {
        (0..SLOTS)
            .map(|s| write::trim_slot(self, s, LINEAGE, horizon).unwrap().changed)
            .fold(false, |a, b| a | b)
    }

    fn records(&mut self) -> u64 {
        read::count_records(self, LINEAGE).unwrap()
    }
}

fn changed(xid: u32, key: i64) -> Held {
    Held {
        index: 100,
        xid,
        kind: CHG,
        key,
        edit_flags: FL_BEFORE,
        operation: OP_UPDATE,
        domain: DOM_ENTITY,
        ..Held::default()
    }
}

impl Pages for Journal {
    type Error = Infallible;

    fn lock(&mut self, slot: usize, _exclusive: bool) -> Result<(), Infallible> {
        assert_eq!(self.locked, None, "holding two slot pages");
        self.locked = Some(slot);
        Ok(())
    }

    fn page(&self) -> &[u8] {
        &self.pages[self.locked.expect("a page is locked")]
    }

    fn release(&mut self) {
        self.locked.take().expect("a page is locked");
    }
}

impl Xids for Journal {
    type Error = Infallible;

    fn aborted(&mut self, xid: u32) -> Result<bool, Infallible> {
        Ok(self.aborted.contains(&xid))
    }
}

impl Writer for Journal {
    fn horizon(&mut self) -> Result<u32, Infallible> {
        Ok(3)
    }

    fn wrote(&mut self, payload: Option<&[u8]>, _compared: u32) -> Result<(), Infallible> {
        match payload {
            Some(p) => self.put(p),
            None => self.release(),
        }
        Ok(())
    }
}

impl Trimmer for Journal {
    fn committed(&mut self, xid: u32) -> Result<bool, Infallible> {
        Ok(!self.aborted.contains(&xid))
    }

    fn store(&mut self, payload: &[u8]) -> Result<(), Infallible> {
        self.put(payload);
        Ok(())
    }
}

#[test]
fn one_transaction_larger_than_a_page_spills_without_trimming() {
    let mut j = Journal::new();
    j.push(500, 1, 600);
    assert!(!read::trimmed(j.trim(), 500));
    assert_eq!(j.keys(500), (1..=600).collect::<Vec<_>>());
}

#[test]
fn aborted_records_are_reclaimed_before_anything_is_trimmed() {
    let mut j = Journal::new();
    j.push(400, 10_000, 7500);
    j.aborted.insert(400);
    j.push(501, 1, 2000);
    assert!(!read::trimmed(j.trim(), 450));
    assert_eq!(j.keys(450).len(), 2000);
    assert!(j.vacuum(3));
    assert_eq!(j.records(), 2000);
    let stores = j.stores;
    assert!(!j.vacuum(3));
    assert_eq!(j.stores, stores);
}

#[test]
fn a_full_journal_evicts_its_oldest_slot() {
    let mut j = Journal::new();
    for s in 0..SLOTS {
        j.push(200 + s as u32, s as i64 * 1000, CAP);
    }
    assert!(!read::trimmed(j.trim(), 200));
    j.push(300, 90_000, 10);
    let trim = j.trim();
    assert!(read::trimmed(trim, 200));
    assert!(!read::trimmed(trim, 201));
    assert_eq!(
        read::changed_keys(&mut j, LINEAGE, 200, u32::MAX, false).unwrap(),
        Err(NoKeys::Trimmed)
    );
}

#[test]
fn a_legacy_page_keeps_its_records_and_gains_a_summary() {
    let mut j = Journal::new();
    let p = &mut j.pages[0];
    p[6..8].copy_from_slice(&1u16.to_le_bytes());
    p[24..32].copy_from_slice(&5i64.to_le_bytes());
    p[32..36].copy_from_slice(&160u32.to_le_bytes());
    p[36..40].copy_from_slice(&CHG.to_le_bytes());
    assert_eq!(j.slot(0).summary().attrs, u64::MAX);
    j.push(176, 6, 1);
    let page = j.slot(0);
    let stats = page.summary();
    assert_eq!((page.nrec(), stats.min_xid, stats.max_xid), (2, 160, 176));
    assert_eq!(stats.attrs, u64::MAX);
}

#[test]
fn held_records_drop_the_reinsert_and_merge_attributes() {
    let mut held = vec![
        Held {
            index: 100,
            xid: 160,
            kind: ADD,
            after_key: 1,
            edit_flags: FL_AFTER,
            operation: OP_INSERT,
            domain: DOM_UNKEYED,
            tid: 42,
            attrs: u64::MAX,
            ..Held::default()
        },
        Held {
            tid: 42,
            attrs: 2,
            ..changed(160, 7)
        },
        Held {
            tid: 43,
            attrs: 4,
            ..changed(160, 7)
        },
    ];
    let n = resolve_changes(&mut held);
    assert_eq!((n, held[0].key, held[0].attrs), (1, 7, 6));
    let mut j = Journal::new();
    j.append(&held[..n]);
    assert_eq!(j.slot(0).summary().attrs, 6);
    j.append(&held[..n]);
    assert_eq!(j.slot(0).nrec(), 1);
    let mut totals = Totals::default();
    assert!(read::unaffected(&mut j, LINEAGE, 160, 1, &mut totals).unwrap());
    assert!(!read::unaffected(&mut j, LINEAGE, 160, 2, &mut totals).unwrap());
    assert!(!read::unchanged(&mut j, LINEAGE, 160, &mut totals).unwrap());
    assert!(read::unchanged(&mut j, LINEAGE, 161, &mut totals).unwrap());
}

#[test]
fn unkeyed_inserts_count_rows_and_overflow_only_a_heap_reader() {
    let mut j = Journal::new();
    let mut rows = Held {
        index: 100,
        xid: 160,
        kind: ADD,
        after_key: 5,
        edit_flags: FL_AFTER,
        operation: OP_INSERT,
        domain: DOM_UNKEYED,
        ..Held::default()
    };
    let mut pair = vec![rows, rows];
    assert_eq!(resolve_changes(&mut pair), 1);
    rows = pair[0];
    assert_eq!(rows.after_key, 10);
    j.append(&[rows]);
    assert_eq!(read::inserted_rows(&mut j, LINEAGE, 160).unwrap(), 10);
    assert_eq!(
        read::changed_keys(&mut j, LINEAGE, 160, 8, true).unwrap(),
        Err(NoKeys::Overflow)
    );
    assert_eq!(
        read::changed_keys(&mut j, LINEAGE, 160, 8, false).unwrap(),
        Ok(Vec::new())
    );
}

#[test]
fn transaction_ids_compare_modulo_their_width() {
    assert!(precedes(u32::MAX - 1, 5));
    assert!(!precedes(5, u32::MAX - 1));
    assert!(precedes(2, u32::MAX));
}
