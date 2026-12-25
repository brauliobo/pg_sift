//! Tail shrink resumption cursors (`TailCursorStore`) and clean-relation stamps
//! (`CleanStampStore`) matching `src/core/maint/sched_tail.c`.

use sift_shm::Oid;

use crate::types::{CleanStamp, MAINT_CLEAN_SLOTS_CAP, MAINT_TAIL_CURSORS_CAP, TailCursor};

#[derive(Copy, Clone, Debug, Default)]
struct TailSlot {
    db: Oid,
    rel: Oid,
    cursor: TailCursor,
}

/// 64-slot ring storing interrupted tail-shrink resumption cursors per `(db, rel)`.
#[derive(Clone, Debug)]
pub struct TailCursorStore {
    slots: Vec<TailSlot>,
    next_evict: usize,
}

impl TailCursorStore {
    pub fn new() -> Self {
        Self {
            slots: vec![TailSlot::default(); MAINT_TAIL_CURSORS_CAP],
            next_evict: 0,
        }
    }

    fn find_idx(&self, db: Oid, rel: Oid) -> Option<usize> {
        self.slots.iter().position(|s| s.db == db && s.rel == rel)
    }

    pub fn get(&self, db: Oid, rel: Oid) -> TailCursor {
        self.find_idx(db, rel)
            .map_or_else(TailCursor::default, |i| self.slots[i].cursor)
    }

    /// Store or clear a tail cursor for `(db, rel)`. A non-running cursor frees the slot.
    pub fn set(&mut self, db: Oid, rel: Oid, cursor: TailCursor) {
        let running = cursor.is_running();
        let idx = if let Some(existing) = self.find_idx(db, rel) {
            Some(existing)
        } else if running {
            self.find_idx(0, 0).or_else(|| {
                let pos = self.next_evict % self.slots.len();
                self.next_evict = self.next_evict.wrapping_add(1);
                Some(pos)
            })
        } else {
            None
        };
        if let Some(i) = idx {
            self.slots[i] = if running {
                TailSlot { db, rel, cursor }
            } else {
                TailSlot::default()
            };
        }
    }

    pub fn purge_rel(&mut self, db: Oid, rel: Oid) {
        for s in &mut self.slots {
            if s.db == db && s.rel == rel {
                *s = TailSlot::default();
            }
        }
    }

    pub fn purge_db(&mut self, db: Oid) {
        for s in &mut self.slots {
            if s.db == db {
                *s = TailSlot::default();
            }
        }
    }
}

impl Default for TailCursorStore {
    fn default() -> Self {
        Self::new()
    }
}

/// 256-slot ring storing clean-relation stamps (`sift_maint_clean_get`/`set`).
#[derive(Clone, Debug)]
pub struct CleanStampStore {
    slots: Vec<CleanStamp>,
    next_evict: usize,
}

impl CleanStampStore {
    pub fn new() -> Self {
        Self {
            slots: vec![CleanStamp::default(); MAINT_CLEAN_SLOTS_CAP],
            next_evict: 0,
        }
    }

    fn find_idx(&self, db: Oid, spc: Oid, relnum: Oid) -> Option<usize> {
        self.slots
            .iter()
            .position(|s| s.relnum == relnum && s.db == db && s.spc == spc)
    }

    pub fn get(&self, db: Oid, spc: Oid, relnum: Oid) -> Option<CleanStamp> {
        if relnum == 0 {
            return None;
        }
        self.find_idx(db, spc, relnum).map(|i| self.slots[i])
    }

    pub fn set(&mut self, stamp: CleanStamp) {
        if stamp.relnum == 0 {
            return;
        }
        let idx = self
            .find_idx(stamp.db, stamp.spc, stamp.relnum)
            .or_else(|| self.find_idx(0, 0, 0))
            .unwrap_or_else(|| {
                let pos = self.next_evict % self.slots.len();
                self.next_evict = self.next_evict.wrapping_add(1);
                pos
            });
        self.slots[idx] = stamp;
    }

    pub fn purge_db(&mut self, db: Oid) {
        for s in &mut self.slots {
            if s.db == db {
                *s = CleanStamp::default();
            }
        }
    }
}

impl Default for CleanStampStore {
    fn default() -> Self {
        Self::new()
    }
}
