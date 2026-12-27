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
    Pages, SLOTS, Slot, Xids, precedes,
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

#[test]
fn transaction_ids_compare_modulo_their_width() {
    assert!(precedes(u32::MAX - 1, 5));
    assert!(!precedes(5, u32::MAX - 1));
    assert!(precedes(2, u32::MAX));
}
