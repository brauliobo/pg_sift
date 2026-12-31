//! Short memories of relations: where the shrinking of a tail goes on, and which relation had nothing to do.

use crate::sched_abi_types::CMaintCleanStamp;
use crate::types::MAINT_TAIL_CURSORS_CAP;
use sift_abi::format::SIFT_BOUND_BYTES;

/// Where the shrinking of the tail of a relation goes on.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTailCursor {
    pub key: [u8; SIFT_BOUND_BYTES],
    pub cycle_hw: u32,
    pub stalls: u16,
    pub progress: bool,
    pub _pad: u8,
}

impl Default for CTailCursor {
    fn default() -> Self {
        Self { key: [0; SIFT_BOUND_BYTES], cycle_hw: 0, stalls: 0, progress: false, _pad: 0 }
    }
}

impl CTailCursor {
    fn is_running(&self) -> bool {
        self.key[0] != 0 || self.progress || self.stalls > 0
    }
}

#[derive(Copy, Clone, Debug, Default)]
struct TailSlot {
    db: u32,
    rel: u32,
    cursor: CTailCursor,
}

#[derive(Debug)]
pub struct TailRing {
    slots: [TailSlot; MAINT_TAIL_CURSORS_CAP],
    next: u32,
}

/// The place of the next entry of a ring that has no free one.
fn turn(next: &mut u32, len: usize) -> usize {
    let at = *next as usize % len;
    *next = next.wrapping_add(1);
    at
}

impl TailRing {
    fn place(&self, db: u32, rel: u32) -> Option<usize> {
        self.slots.iter().position(|s| s.rel == rel && s.db == db)
    }

    pub fn get(&self, db: u32, rel: u32) -> CTailCursor {
        self.place(db, rel).map_or_else(CTailCursor::default, |i| self.slots[i].cursor)
    }

    pub fn set(&mut self, db: u32, rel: u32, cursor: CTailCursor) {
        let place = self.place(db, rel);
        if !cursor.is_running() {
            if let Some(i) = place {
                self.slots[i] = TailSlot::default();
            }
            return;
        }
        let i = place.or_else(|| self.place(0, 0)).unwrap_or_else(|| turn(&mut self.next, self.slots.len()));
        self.slots[i] = TailSlot { db, rel, cursor };
    }
}

/// Stamps of the last `N` relations that were found clean.
#[derive(Debug)]
pub struct CleanRing<const N: usize> {
    slots: [CMaintCleanStamp; N],
    next: u32,
}

impl<const N: usize> Default for CleanRing<N> {
    fn default() -> Self {
        Self { slots: [CMaintCleanStamp::default(); N], next: 0 }
    }
}

impl<const N: usize> CleanRing<N> {
    fn place(&self, db: u32, spc: u32, relnum: u32) -> Option<usize> {
        self.slots.iter().position(|s| s.relnum == relnum && s.db == db && s.spc == spc)
    }

    pub fn get(&self, db: u32, spc: u32, relnum: u32) -> Option<CMaintCleanStamp> {
        self.place(db, spc, relnum).map(|i| self.slots[i])
    }

    pub fn set(&mut self, stamp: CMaintCleanStamp) {
        let place = self.place(stamp.db, stamp.spc, stamp.relnum).or_else(|| self.place(0, 0, 0));
        let i = place.unwrap_or_else(|| turn(&mut self.next, N));
        self.slots[i] = stamp;
    }
}
