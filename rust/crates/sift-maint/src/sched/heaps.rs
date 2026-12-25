//! 4 intrusive binary heaps (`evict`, `ready_max[hot/cold]`, `ready_age[hot/cold]`, `delay`),
//! `(db, rel)` lookup lists, and per-database directory (`src/core/maint/sched_index.c`).

use std::collections::HashMap;

use sift_shm::Oid;

use crate::types::{
    MaintCursor, MaintKind, MaintPhase, MaintTally, PacerTier, SkipReason, SlotState,
};

pub const NO_POS: u16 = u16::MAX;
pub const HEAP_FLAG_IN_DELAY: u8 = 0x02;
pub const HEAP_FLAG_COLD: u8 = 0x04;
const PICK_FRONTIER_CAP: usize = 512;

/// Which of the 4 intrusive binary heaps is being ordered (`HeapKind`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum HeapKind {
    /// Min-score (tie-break newest `enqueued_at`) for O(1) eviction victim lookup.
    Evict,
    /// Max-score (tie-break oldest `enqueued_at`) for O(log N) priority picking.
    ReadyMax,
    /// Oldest `enqueued_at` for O(log N) `PickMode::Fair` anti-starvation picking.
    ReadyAge,
    /// Earliest `not_before` for O(log N) delayed/backed-off slot promotion.
    Delay,
}

/// Unique deduplication key for a maintenance slot.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct SlotKey {
    pub db: Oid,
    pub rel: Oid,
    pub kind: MaintKind,
    pub part_id: u64,
    pub prepared_xid: u32,
}

/// One slot in the 65536-slot maintenance queue (`SiftMaintSlot` + side arrays).
#[derive(Clone, Debug, Default)]
pub struct MaintSlot {
    pub db: Oid,
    pub rel: Oid,
    pub kind: MaintKind,
    pub tier: PacerTier,
    pub state: SlotState,
    pub rerun: bool,
    pub score: u32,
    pub part_id: u64,
    pub prepared_xid: u32,
    pub base_rel: Oid,
    pub refresh_flags: u8,
    pub enqueued_at: i64,
    pub first_due: i64,
    pub not_before: i64,
    pub claimed_at: i64,
    pub pid: i32,
    pub claim_gen: u32,
    pub failures: u32,
    pub crashes: u32,
    pub inherited_failures: u32,
    pub phase: MaintPhase,
    pub quanta: u8,
    pub active_pos: u16,
    pub last_sqlstate: u32,
    pub done: u64,
    pub total: u64,
    pub bytes_written: u64,
    pub last_skip: SkipReason,
    pub backoff_hits: u8,
    pub backed_off: bool,
    pub unsettled_horizon: u64,
    pub slot_seq: u64,
    pub cursor: MaintCursor,
    pub tally: MaintTally,
    // Intrusive heap positions (NO_POS when not in that heap)
    pub evict_pos: u16,
    pub ready_pos: u16,
    pub age_pos: u16,
    pub heap_flags: u8,
}

impl MaintSlot {
    #[inline]
    pub const fn key(&self) -> SlotKey {
        SlotKey {
            db: self.db,
            rel: self.rel,
            kind: self.kind,
            part_id: if self.kind.is_part_parallel(self.part_id) {
                self.part_id
            } else {
                0
            },
            prepared_xid: self.prepared_xid,
        }
    }

    #[inline]
    pub const fn is_cold(&self) -> bool {
        self.tier.is_cold()
    }
}

/// Per-database queued slot directory entry (`SiftMaintDbDir`).
#[derive(Clone, Debug, Default)]
pub struct DbDirEntry {
    pub slots: Vec<u16>,
    pub tier_count: [u32; PacerTier::COUNT],
}

impl DbDirEntry {
    #[inline]
    pub fn count(&self) -> usize {
        self.slots.len()
    }

    #[inline]
    pub fn cold_count(&self) -> u32 {
        self.tier_count[PacerTier::P2.index()] + self.tier_count[PacerTier::P3.index()]
    }
}

/// Slot metadata interface shared by `MaintSlot` and the C-ABI `CMaintSlot` bridge.
pub trait HeapSlot {
    fn heap_key(&self) -> (u32, i64, i64);
    fn set_heap_pos(&mut self, kind: HeapKind, pos: u16);
}

impl HeapSlot for MaintSlot {
    #[inline]
    fn heap_key(&self) -> (u32, i64, i64) {
        (self.score, self.enqueued_at, self.not_before)
    }

    #[inline]
    fn set_heap_pos(&mut self, kind: HeapKind, pos: u16) {
        match kind {
            HeapKind::Evict => self.evict_pos = pos,
            HeapKind::ReadyAge => self.age_pos = pos,
            HeapKind::ReadyMax | HeapKind::Delay => self.ready_pos = pos,
        }
    }
}

/// Comparator for the 4 intrusive heaps matching `heap_cmp` in `sched_pick.h`.
#[inline]
pub fn heap_cmp_slot<T: HeapSlot>(slots: &[T], kind: HeapKind, a: u16, b: u16) -> bool {
    let (a_score, a_enq, a_nb) = slots[a as usize].heap_key();
    let (b_score, b_enq, b_nb) = slots[b as usize].heap_key();
    match kind {
        HeapKind::Evict => {
            if a_score != b_score {
                a_score < b_score
            } else if a_enq != b_enq {
                a_enq > b_enq
            } else {
                a < b
            }
        }
        HeapKind::ReadyMax => {
            if a_score != b_score {
                a_score > b_score
            } else if a_enq != b_enq {
                a_enq < b_enq
            } else {
                a < b
            }
        }
        HeapKind::ReadyAge => {
            if a_enq != b_enq {
                a_enq < b_enq
            } else {
                a < b
            }
        }
        HeapKind::Delay => {
            if a_nb != b_nb {
                a_nb < b_nb
            } else {
                a < b
            }
        }
    }
}

/// Comparator for the 4 intrusive heaps over `MaintSlot`.
#[inline]
pub fn heap_cmp(slots: &[MaintSlot], kind: HeapKind, a: u16, b: u16) -> bool {
    heap_cmp_slot(slots, kind, a, b)
}

/// Generic intrusive heap sift-up over any [`HeapSlot`] slice.
pub fn heap_sift_up<T: HeapSlot>(
    slots: &mut [T],
    kind: HeapKind,
    heap: &mut [u16],
    mut pos: usize,
) {
    let slot_idx = heap[pos];
    while pos > 0 {
        let parent = (pos - 1) >> 1;
        if !heap_cmp_slot(slots, kind, slot_idx, heap[parent]) {
            break;
        }
        heap[pos] = heap[parent];
        slots[heap[pos] as usize].set_heap_pos(kind, pos as u16);
        pos = parent;
    }
    heap[pos] = slot_idx;
    slots[slot_idx as usize].set_heap_pos(kind, pos as u16);
}

/// Generic intrusive heap sift-down over any [`HeapSlot`] slice.
pub fn heap_sift_down<T: HeapSlot>(
    slots: &mut [T],
    kind: HeapKind,
    heap: &mut [u16],
    n: usize,
    mut pos: usize,
) {
    let slot_idx = heap[pos];
    loop {
        let left = (pos << 1) + 1;
        let right = left + 1;
        let mut best = pos;
        if left < n && heap_cmp_slot(slots, kind, heap[left], slot_idx) {
            best = left;
        }
        if right < n {
            let cmp_against = if best == pos { slot_idx } else { heap[best] };
            if heap_cmp_slot(slots, kind, heap[right], cmp_against) {
                best = right;
            }
        }
        if best == pos {
            break;
        }
        heap[pos] = heap[best];
        slots[heap[pos] as usize].set_heap_pos(kind, pos as u16);
        pos = best;
    }
    heap[pos] = slot_idx;
    slots[slot_idx as usize].set_heap_pos(kind, pos as u16);
}

/// Push `slot_idx` into a fixed-backing-array intrusive heap (`len` updated in place).
pub fn heap_push_slice<T: HeapSlot>(
    slots: &mut [T],
    kind: HeapKind,
    heap: &mut [u16],
    len: &mut u32,
    slot_idx: u16,
) {
    let pos = *len as usize;
    *len += 1;
    heap[pos] = slot_idx;
    heap_sift_up(slots, kind, heap, pos);
}

/// Remove element at `pos` from a fixed-backing-array intrusive heap (`len` updated in place).
pub fn heap_remove_slice<T: HeapSlot>(
    slots: &mut [T],
    kind: HeapKind,
    heap: &mut [u16],
    len: &mut u32,
    pos: usize,
) {
    *len -= 1;
    let last = *len as usize;
    if pos == last {
        return;
    }
    heap[pos] = heap[last];
    slots[heap[pos] as usize].set_heap_pos(kind, pos as u16);
    if pos > 0 && heap_cmp_slot(slots, kind, heap[pos], heap[(pos - 1) >> 1]) {
        heap_sift_up(slots, kind, heap, pos);
    } else {
        heap_sift_down(slots, kind, heap, last, pos);
    }
}

/// Generic frontier binary-heap sift-down after popping root.
#[inline]
pub fn frontier_sift_down_by<F>(pos: &mut [usize], len: usize, last: usize, cmp: F)
where
    F: Fn(usize, usize) -> bool,
{
    let mut k = 0usize;
    loop {
        let l = (k << 1) + 1;
        let r = l + 1;
        let mut best = k;
        if l < len && cmp(pos[l], last) {
            best = l;
        }
        if r < len {
            let cmp_idx = if best == k { last } else { pos[best] };
            if cmp(pos[r], cmp_idx) {
                best = r;
            }
        }
        if best == k {
            break;
        }
        pos[k] = pos[best];
        k = best;
    }
    pos[k] = last;
}

fn heap_push(slots: &mut [MaintSlot], kind: HeapKind, heap: &mut Vec<u16>, slot_idx: u16) {
    let pos = heap.len();
    heap.push(slot_idx);
    heap_sift_up(slots, kind, heap, pos);
}

fn heap_remove_at(slots: &mut [MaintSlot], kind: HeapKind, heap: &mut Vec<u16>, pos: usize) {
    let Some(last) = heap.pop() else {
        return;
    };
    if pos >= heap.len() {
        return;
    }
    heap[pos] = last;
    slots[last as usize].set_heap_pos(kind, pos as u16);
    let len = heap.len();
    if pos > 0 && heap_cmp_slot(slots, kind, heap[pos], heap[(pos - 1) >> 1]) {
        heap_sift_up(slots, kind, heap, pos);
    } else {
        heap_sift_down(slots, kind, heap, len, pos);
    }
}

/// Complete intrusive index set over queued [`MaintSlot`]s:
/// 4 binary heaps + `(db, rel)` bucket index + per-`db` directory.
#[derive(Clone, Debug, Default)]
pub struct MaintIndex {
    pub evict_heap: Vec<u16>,
    /// `[0]` = hot (`P0..P1`), `[1]` = cold (`P2..P3`).
    pub ready_max: [Vec<u16>; 2],
    /// `[0]` = hot (`P0..P1`), `[1]` = cold (`P2..P3`).
    pub ready_age: [Vec<u16>; 2],
    pub delay_heap: Vec<u16>,
    pub rel_map: HashMap<(Oid, Oid), Vec<u16>>,
    pub db_dir: HashMap<Oid, DbDirEntry>,
}

impl MaintIndex {
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert queued slot `idx` into all relevant heaps and lookup indexes.
    pub fn insert(&mut self, slots: &mut [MaintSlot], idx: u16) {
        let s = &mut slots[idx as usize];
        let db = s.db;
        let rel = s.rel;
        let tier = s.tier;
        let cold = usize::from(tier.is_cold());
        let delayed = s.not_before > 0;

        self.rel_map.entry((db, rel)).or_default().push(idx);
        let dir = self.db_dir.entry(db).or_default();
        dir.slots.push(idx);
        dir.tier_count[tier.index()] += 1;

        s.heap_flags = if cold == 1 { HEAP_FLAG_COLD } else { 0 };
        heap_push(slots, HeapKind::Evict, &mut self.evict_heap, idx);
        if delayed {
            slots[idx as usize].heap_flags |= HEAP_FLAG_IN_DELAY;
            heap_push(slots, HeapKind::Delay, &mut self.delay_heap, idx);
        } else {
            heap_push(slots, HeapKind::ReadyMax, &mut self.ready_max[cold], idx);
            heap_push(slots, HeapKind::ReadyAge, &mut self.ready_age[cold], idx);
        }
    }

    /// Remove queued slot `idx` from all heaps and lookup indexes.
    pub fn remove(&mut self, slots: &mut [MaintSlot], idx: u16) {
        let s = &slots[idx as usize];
        let db = s.db;
        let rel = s.rel;
        let tier = s.tier;
        let flags = s.heap_flags;
        let cold = usize::from((flags & HEAP_FLAG_COLD) != 0);
        let evict_pos = s.evict_pos as usize;
        let ready_pos = s.ready_pos as usize;
        let age_pos = s.age_pos as usize;

        if let Some(list) = self.rel_map.get_mut(&(db, rel)) {
            if let Some(p) = list.iter().position(|&x| x == idx) {
                list.swap_remove(p);
            }
            if list.is_empty() {
                self.rel_map.remove(&(db, rel));
            }
        }
        if let Some(dir) = self.db_dir.get_mut(&db) {
            if let Some(p) = dir.slots.iter().position(|&x| x == idx) {
                dir.slots.swap_remove(p);
            }
            dir.tier_count[tier.index()] = dir.tier_count[tier.index()].saturating_sub(1);
            if dir.slots.is_empty() {
                self.db_dir.remove(&db);
            }
        }

        heap_remove_at(slots, HeapKind::Evict, &mut self.evict_heap, evict_pos);
        if (flags & HEAP_FLAG_IN_DELAY) != 0 {
            heap_remove_at(slots, HeapKind::Delay, &mut self.delay_heap, ready_pos);
        } else {
            heap_remove_at(
                slots,
                HeapKind::ReadyMax,
                &mut self.ready_max[cold],
                ready_pos,
            );
            heap_remove_at(
                slots,
                HeapKind::ReadyAge,
                &mut self.ready_age[cold],
                age_pos,
            );
        }
        let s = &mut slots[idx as usize];
        s.heap_flags = 0;
        s.evict_pos = NO_POS;
        s.ready_pos = NO_POS;
        s.age_pos = NO_POS;
    }

    /// Return the lowest-priority evictable queued slot strictly below `score`
    /// (`QuarantineMark` is never evicted).
    pub fn evict_victim(&self, slots: &[MaintSlot], score: u32) -> Option<usize> {
        let &v = self.evict_heap.first()?;
        let s = &slots[v as usize];
        if s.kind == MaintKind::QuarantineMark {
            return None;
        }
        if s.score < score {
            Some(v as usize)
        } else {
            None
        }
    }
}

/// Read-only best-first heap frontier iterator matching `HeapFrontier` in `sched_pick.c`.
#[derive(Debug)]
pub struct HeapFrontier<'a> {
    slots: &'a [MaintSlot],
    heap: &'a [u16],
    kind: HeapKind,
    pos: Vec<usize>,
    pub overflowed: bool,
}

impl<'a> HeapFrontier<'a> {
    pub fn new(slots: &'a [MaintSlot], heap: &'a [u16], kind: HeapKind) -> Self {
        let mut f = Self {
            slots,
            heap,
            kind,
            pos: Vec::with_capacity(32),
            overflowed: false,
        };
        if !heap.is_empty() {
            f.push(0);
        }
        f
    }

    fn push(&mut self, hpos: usize) {
        if hpos >= self.heap.len() {
            return;
        }
        if self.pos.len() >= PICK_FRONTIER_CAP {
            self.overflowed = true;
            return;
        }
        let mut k = self.pos.len();
        self.pos.push(hpos);
        while k > 0 {
            let p = (k - 1) >> 1;
            if !heap_cmp(
                self.slots,
                self.kind,
                self.heap[hpos],
                self.heap[self.pos[p]],
            ) {
                break;
            }
            self.pos[k] = self.pos[p];
            k = p;
        }
        self.pos[k] = hpos;
    }

    pub fn pop(&mut self) -> Option<usize> {
        let top = *self.pos.first()?;
        let last = self.pos.pop()?;
        if !self.pos.is_empty() {
            let len = self.pos.len();
            let slots = self.slots;
            let heap = self.heap;
            let kind = self.kind;
            frontier_sift_down_by(&mut self.pos, len, last, |a, b| {
                heap_cmp(slots, kind, heap[a], heap[b])
            });
        }
        self.push((top << 1) + 1);
        self.push((top << 1) + 2);
        Some(self.heap[top] as usize)
    }
}
