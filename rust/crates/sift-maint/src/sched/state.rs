//! The maintenance queue: slots found by request, by relation and by database, and in the order they are served.

use super::databases::{DB_DIR_CAP, DB_DIR_HASH, DB_DIR_WORDS, DBSTATE_CAP, DBSTATE_HASH, DbDir};
use super::heaps::{HeapKind, HeapSlot, heap_push_slice, heap_remove_slice};
use super::observe::{CMaintHistoryEntry, CMaintRelObs};
use super::request::{CMaintCursor, CMaintPartKey8, CMaintReq, CMaintTally, REFRESH_BUILDING_FAST, TIER_P1};
use super::stamps::{CleanRing, TailRing};
#[cfg(feature = "testing")]
use super::watch::TestWatch;
use crate::maint_inspect_abi_types::{SIFT_MAINT_HISTORY_SLOTS, SIFT_MAINT_REL_OBS};
use crate::maint_shm_consts::{SIFT_PHASE_QUEUED, SIFT_SLOT_CLAIMED};
use crate::maint_shm_types::{CMaintRecent, CMaintStats};
use crate::sched_abi_types::{CMaintDbState, CMaintLive, CMaintRelHold, CMaintWorkerSlot};
use crate::shm_defer::{
    CMaintJobErr, SIFT_MAINT_FREE_WORDS, SIFT_MAINT_HASH_SIZE, SIFT_MAINT_JOB_ERRS, SIFT_MAINT_RECENT,
    SIFT_MAINT_REFUSED, SIFT_MK_TAIL_SHRINK, part_parallel,
};
use crate::types::{MAINT_CLEAN_SLOTS_CAP, MAINT_SLOTS, MAX_WORKERS, PacerTier};
use sift_host::pg_consts::{SIFT_MAINT_REL_HOLDS, SIFT_MK_DERIVED_REFRESH};
use sift_shm::fmix64;

pub const SLOT_QUEUED: u8 = 1;
const REL_BUCKETS: usize = 16_384;
const NO_POS: u16 = u16::MAX;
const IN_DELAY: u8 = 0x02;
const COLD: u8 = 0x04;

/// A request in the queue or in the hands of a worker.
#[derive(Copy, Clone, Debug, Default)]
pub struct Slot {
    pub db: u32,
    pub rel: u32,
    pub kind: u8,
    pub tier: u8,
    pub state: u8,
    pub rerun: bool,
    pub score: u32,
    pub part_id: u64,
    pub enqueued_at: i64,
    pub not_before: i64,
    pub claimed_at: i64,
    pub pid: i32,
    pub generation: u32,
    pub failures: u32,
    pub crashes: u32,
    pub phase: u8,
    pub quanta: u8,
    pub(super) active_pos: u16,
    pub last_sqlstate: u32,
    pub done: u64,
    pub total: u64,
    pub bytes_written: u64,
    pub inherited_failures: u32,
    rel_prev: i32,
    pub(super) rel_next: i32,
    db_prev: i32,
    pub(super) db_next: i32,
    evict_pos: u16,
    ready_pos: u16,
    age_pos: u16,
    db_dir_idx: u16,
    heap_flags: u8,
    pub last_skip: u8,
    pub backoff_hits: u8,
    pub backed_off: bool,
}
const _: () = assert!(size_of::<Slot>() == 128);

impl Slot {
    pub fn kind(&self) -> u32 {
        u32::from(self.kind)
    }

    pub fn tier(&self) -> u32 {
        u32::from(self.tier)
    }

    pub fn is_queued(&self) -> bool {
        self.state == SLOT_QUEUED
    }

    pub fn is_claimed(&self) -> bool {
        self.state == SIFT_SLOT_CLAIMED
    }

    pub fn is_of(&self, db: u32, rel: u32) -> bool {
        self.db == db && self.rel == rel
    }
}

impl HeapSlot for Slot {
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

/// Slot numbers with the first to serve on top.
#[derive(Debug)]
pub struct SlotHeap {
    len: u32,
    at: [u16; MAINT_SLOTS],
}

impl SlotHeap {
    fn push(&mut self, slots: &mut [Slot], kind: HeapKind, i: usize) {
        heap_push_slice(slots, kind, &mut self.at, &mut self.len, i as u16);
    }

    fn remove(&mut self, slots: &mut [Slot], kind: HeapKind, pos: u16) {
        heap_remove_slice(slots, kind, &mut self.at, &mut self.len, usize::from(pos));
    }

    pub fn as_slice(&self) -> &[u16] {
        &self.at[..self.len as usize]
    }

    pub fn top(&self) -> Option<usize> {
        self.as_slice().first().map(|&i| usize::from(i))
    }
}

/// A request that found the queue full.
#[derive(Copy, Clone, Debug, Default)]
pub struct Refused {
    pub db: u32,
    pub rel: u32,
    pub kind: u8,
    pub tier: u8,
    pub score: u32,
    pub part_id: u64,
    pub refused_at: i64,
    pub req_seq: u64,
    pub prepared_xid: u32,
    pub part_key: CMaintPartKey8,
}

/// Everything the lock of the maintenance table protects. All bytes zero is a valid value; [`MaintState::init`]
/// makes it an empty queue.
#[derive(Debug)]
pub struct MaintState {
    pub(super) max_workers: u32,
    pub(super) naptime_ms: u32,
    pub(super) active_workers: u32,
    pub nqueued: u32,
    pub nclaimed: u32,
    pub(super) claim_seq: u32,
    pub spawn_seq: u32,
    pub(super) next_gen: u32,
    pub(super) req_seq: u64,
    pub(super) stats: CMaintStats,
    pub(super) worker: [CMaintWorkerSlot; MAX_WORKERS],
    khash: [u32; MAINT_SLOTS],
    pub slot: [Slot; MAINT_SLOTS],
    pub(super) slot_seq: [u64; MAINT_SLOTS],
    pub(super) prepared_xid: [u32; MAINT_SLOTS],
    pub cursor: [CMaintCursor; MAINT_SLOTS],
    pub(super) part_key: [CMaintPartKey8; MAINT_SLOTS],
    pub(super) unsettled_horizon: [u64; MAINT_SLOTS],
    pub(super) first_due: [i64; MAINT_SLOTS],
    pub(super) tally: [CMaintTally; MAINT_SLOTS],
    hash_idx: [i32; SIFT_MAINT_HASH_SIZE],
    free_bits: [u64; SIFT_MAINT_FREE_WORDS],
    queued: [u16; MAINT_SLOTS],
    claimed: [u16; MAINT_SLOTS],
    pub(super) live: [CMaintLive; MAX_WORKERS],
    pub(super) recent: [CMaintRecent; SIFT_MAINT_RECENT],
    pub(super) queued_tier: [u32; PacerTier::COUNT],
    pub npart_queued: u32,
    pub(super) nqueued_building_fast: u32,
    pub rescan_needed: bool,
    pub(super) tail_deferred: bool,
    pub(super) dbstate: [CMaintDbState; DBSTATE_CAP],
    pub nrefused: u32,
    pub refused: [Refused; SIFT_MAINT_REFUSED],
    evict: SlotHeap,
    pub(super) ready_max: [SlotHeap; 2],
    pub(super) ready_age: [SlotHeap; 2],
    pub(super) delay: SlotHeap,
    pub(super) db_dir_overflow: u32,
    pub(super) dbstate_active: u32,
    rel_head: [i32; REL_BUCKETS],
    pub(super) db_dir: [DbDir; DB_DIR_CAP],
    pub(super) db_dir_hash: [i16; DB_DIR_HASH],
    pub(super) db_dir_free: [u64; DB_DIR_WORDS],
    pub(super) dbstate_hash: [i16; DBSTATE_HASH],
    pub(super) rel_holds: [CMaintRelHold; SIFT_MAINT_REL_HOLDS],
    pub(super) rel_holds_active: u32,
    pub(super) job_errs: [CMaintJobErr; SIFT_MAINT_JOB_ERRS],
    pub(super) job_errs_next: u32,
    pub tail: TailRing,
    pub clean: CleanRing<MAINT_CLEAN_SLOTS_CAP>,
    pub(super) rel_obs: [CMaintRelObs; SIFT_MAINT_REL_OBS],
    pub(super) rel_obs_next: u32,
    pub(super) history: [CMaintHistoryEntry; SIFT_MAINT_HISTORY_SLOTS],
    pub(super) history_seq: u64,
    #[cfg(feature = "testing")]
    pub watch: TestWatch,
}

fn rel_bucket(db: u32, rel: u32) -> usize {
    (fmix64((u64::from(db) << 32) | u64::from(rel)) as usize) & (REL_BUCKETS - 1)
}

fn partition_key(kind: u32, part: u64) -> u64 {
    if part_parallel(kind, part) { part } else { 0 }
}

pub(super) fn key_hash(r: &CMaintReq) -> u32 {
    let mut x = ((u64::from(r.db) << 32) | u64::from(r.rel)).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ (u64::from(r.kind) + 1).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    x ^= fmix64(partition_key(r.kind, r.part_id)) ^ fmix64(u64::from(r.prepared_xid));
    ((x >> 32) as u32).max(1)
}

impl Refused {
    pub(super) fn is_for(&self, r: &CMaintReq) -> bool {
        self.db == r.db
            && self.rel == r.rel
            && u32::from(self.kind) == r.kind
            && self.prepared_xid == r.prepared_xid
            && partition_key(r.kind, self.part_id) == partition_key(r.kind, r.part_id)
    }
}

impl MaintState {
    /// Makes zeroed memory an empty queue.
    pub fn init(&mut self) {
        self.hash_idx.fill(-1);
        self.free_bits.fill(u64::MAX);
        self.rel_head.fill(-1);
        self.db_dir_hash.fill(-1);
        self.db_dir_free.fill(u64::MAX);
        self.dbstate_hash.fill(-1);
    }

    pub fn set_limits(&mut self, max_workers: u32, naptime_ms: u32) {
        self.max_workers = max_workers.min(MAX_WORKERS as u32);
        self.naptime_ms = naptime_ms;
    }

    pub(super) fn occupancy(&self) -> u32 {
        self.nqueued + self.nclaimed
    }

    pub(super) fn queued(&self) -> &[u16] {
        &self.queued[..self.nqueued as usize]
    }

    pub(super) fn claimed(&self) -> &[u16] {
        &self.claimed[..self.nclaimed as usize]
    }

    pub(super) fn claimed_slots(&self) -> impl Iterator<Item = &Slot> {
        self.claimed().iter().map(|&i| &self.slot[usize::from(i)])
    }

    /// The queued slots of a relation, the newest first.
    pub(super) fn of_rel(&self, db: u32, rel: u32) -> impl Iterator<Item = usize> {
        self.chain(self.rel_head[rel_bucket(db, rel)], |s| s.rel_next).filter(move |&i| self.slot[i].is_of(db, rel))
    }

    pub(super) fn chain(&self, head: i32, next: impl Fn(&Slot) -> i32) -> impl Iterator<Item = usize> {
        let at = |i: i32| usize::try_from(i).ok();
        core::iter::successors(at(head), move |&i| at(next(&self.slot[i])))
    }

    pub(super) fn is_building_fast(&self, i: usize) -> bool {
        self.slot[i].kind() == SIFT_MK_DERIVED_REFRESH
            && (self.part_key[i].refresh().flags & REFRESH_BUILDING_FAST) != 0
    }

    pub(super) fn find(&self, r: &CMaintReq) -> Option<usize> {
        let (h, part) = (key_hash(r), partition_key(r.kind, r.part_id));
        let mut p = h as usize & (SIFT_MAINT_HASH_SIZE - 1);
        while let Ok(i) = usize::try_from(self.hash_idx[p]) {
            let s = &self.slot[i];
            if self.khash[i] == h
                && s.is_of(r.db, r.rel)
                && s.kind() == r.kind
                && self.prepared_xid[i] == r.prepared_xid
                && partition_key(r.kind, s.part_id) == part
            {
                return Some(i);
            }
            p = (p + 1) & (SIFT_MAINT_HASH_SIZE - 1);
        }
        None
    }

    pub(super) fn first_free(&self) -> Option<usize> {
        self.free_bits.iter().position(|&word| word != 0).map(|w| w * 64 + self.free_bits[w].trailing_zeros() as usize)
    }

    pub(super) fn take_slot(&mut self, i: usize, h: u32) {
        let mask = SIFT_MAINT_HASH_SIZE - 1;
        let mut p = h as usize & mask;
        while self.hash_idx[p] >= 0 {
            p = (p + 1) & mask;
        }
        self.hash_idx[p] = i as i32;
        self.khash[i] = h;
        self.free_bits[i / 64] &= !(1u64 << (i % 64));
    }

    pub(super) fn unhash(&mut self, i: usize) {
        let mask = SIFT_MAINT_HASH_SIZE - 1;
        let mut hole = self.khash[i] as usize & mask;
        while self.hash_idx[hole] != i as i32 {
            hole = (hole + 1) & mask;
        }
        let mut p = (hole + 1) & mask;
        while let Ok(entry) = usize::try_from(self.hash_idx[p]) {
            let home = self.khash[entry] as usize & mask;
            if (p.wrapping_sub(home) & mask) >= (p.wrapping_sub(hole) & mask) {
                self.hash_idx[hole] = entry as i32;
                hole = p;
            }
            p = (p + 1) & mask;
        }
        self.hash_idx[hole] = -1;
    }

    /// Puts a queued slot into the lists and heaps that find it.
    pub(super) fn index(&mut self, i: usize) {
        let Slot { db, rel, tier, not_before, .. } = self.slot[i];
        let cold = tier > TIER_P1 as u8;
        let head = &mut self.rel_head[rel_bucket(db, rel)];
        let next = core::mem::replace(head, i as i32);
        self.slot[i].rel_prev = -1;
        self.slot[i].rel_next = next;
        if let Ok(n) = usize::try_from(next) {
            self.slot[n].rel_prev = i as i32;
        }
        let dir = self.db_dir_acquire(db);
        self.slot[i].db_dir_idx = dir.map_or(NO_POS, |d| d as u16);
        self.slot[i].db_prev = -1;
        self.slot[i].db_next = -1;
        if let Some(d) = dir {
            let next = self.db_dir[d].push(i, tier, cold);
            self.slot[i].db_next = next.map_or(-1, |n| n as i32);
            if let Some(n) = next {
                self.slot[n].db_prev = i as i32;
            }
        } else {
            self.db_dir_overflow += 1;
        }
        self.slot[i].heap_flags = if cold { COLD } else { 0 };
        self.evict.push(&mut self.slot, HeapKind::Evict, i);
        if not_before > 0 {
            self.slot[i].heap_flags |= IN_DELAY;
            self.delay.push(&mut self.slot, HeapKind::Delay, i);
        } else {
            self.ready_max[usize::from(cold)].push(&mut self.slot, HeapKind::ReadyMax, i);
            self.ready_age[usize::from(cold)].push(&mut self.slot, HeapKind::ReadyAge, i);
        }
    }

    pub(super) fn unindex(&mut self, i: usize) {
        let s = self.slot[i];
        let cold = usize::from((s.heap_flags & COLD) != 0);
        match usize::try_from(s.rel_prev) {
            Ok(prev) => self.slot[prev].rel_next = s.rel_next,
            Err(_) => self.rel_head[rel_bucket(s.db, s.rel)] = s.rel_next,
        }
        if let Ok(next) = usize::try_from(s.rel_next) {
            self.slot[next].rel_prev = s.rel_prev;
        }
        if s.db_dir_idx == NO_POS {
            self.db_dir_overflow = self.db_dir_overflow.saturating_sub(1);
        } else {
            let d = usize::from(s.db_dir_idx);
            match usize::try_from(s.db_prev) {
                Ok(prev) => self.slot[prev].db_next = s.db_next,
                Err(_) => self.db_dir[d].set_head(s.db_next),
            }
            if let Ok(next) = usize::try_from(s.db_next) {
                self.slot[next].db_prev = s.db_prev;
            }
            if self.db_dir[d].remove(s.tier, cold != 0) {
                self.db_dir_release(d);
            }
        }
        self.evict.remove(&mut self.slot, HeapKind::Evict, s.evict_pos);
        if (s.heap_flags & IN_DELAY) != 0 {
            self.delay.remove(&mut self.slot, HeapKind::Delay, s.ready_pos);
        } else {
            self.ready_max[cold].remove(&mut self.slot, HeapKind::ReadyMax, s.ready_pos);
            self.ready_age[cold].remove(&mut self.slot, HeapKind::ReadyAge, s.age_pos);
        }
        let s = &mut self.slot[i];
        (s.rel_prev, s.rel_next, s.db_prev, s.db_next) = (-1, -1, -1, -1);
        s.db_dir_idx = NO_POS;
        s.heap_flags = 0;
    }

    /// The queued slot that a request with this score may push out.
    pub(super) fn evict_victim(&self, score: u32) -> Option<usize> {
        self.evict.top().filter(|&i| {
            self.slot[i].kind() != sift_host::pg_consts::SIFT_MK_QUARANTINE_MARK && self.slot[i].score < score
        })
    }

    /// Adds a slot to the queue, to run at `not_before` or later.
    pub(super) fn requeue(&mut self, i: usize, not_before: i64) {
        let nq = self.nqueued;
        let s = &mut self.slot[i];
        s.state = SLOT_QUEUED;
        s.pid = 0;
        s.rerun = false;
        s.inherited_failures = 0;
        s.phase = SIFT_PHASE_QUEUED;
        s.not_before = s.not_before.max(not_before);
        if s.not_before == 0 {
            s.backoff_hits = 0;
        }
        s.active_pos = nq as u16;
        self.queued[nq as usize] = i as u16;
        self.nqueued = nq + 1;
        let s = &self.slot[i];
        self.queued_tier[usize::from(s.tier)] += 1;
        self.npart_queued += u32::from(part_parallel(s.kind(), s.part_id));
        self.nqueued_building_fast += u32::from(self.is_building_fast(i));
        self.index(i);
    }

    pub(super) fn dequeue(&mut self, i: usize) {
        self.unindex(i);
        let s = &self.slot[i];
        self.queued_tier[usize::from(s.tier)] -= 1;
        self.npart_queued -= u32::from(part_parallel(s.kind(), s.part_id));
        self.nqueued_building_fast -= u32::from(self.is_building_fast(i));
        let pos = s.active_pos;
        self.nqueued -= 1;
        let last = self.queued[self.nqueued as usize];
        self.queued[usize::from(pos)] = last;
        self.slot[usize::from(last)].active_pos = pos;
    }

    /// Puts a slot that has left the queue at the end of the claimed ones.
    pub(super) fn add_claimed(&mut self, i: usize, live: CMaintLive) {
        let nc = self.nclaimed as usize;
        self.slot[i].active_pos = nc as u16;
        self.live[nc] = live;
        self.claimed[nc] = i as u16;
        self.nclaimed += 1;
    }

    pub(super) fn unclaim(&mut self, i: usize) {
        let pos = self.slot[i].active_pos;
        self.nclaimed -= 1;
        let end = self.nclaimed as usize;
        let last = self.claimed[end];
        self.claimed[usize::from(pos)] = last;
        self.slot[usize::from(last)].active_pos = pos;
        self.live[usize::from(pos)] = self.live[end];
        self.live[end] = CMaintLive::default();
    }

    pub(super) fn free_slot(&mut self, i: usize) {
        self.unhash(i);
        self.slot[i] = Slot::default();
        self.cursor[i] = CMaintCursor::default();
        self.unsettled_horizon[i] = 0;
        self.tally[i] = CMaintTally::default();
        self.khash[i] = 0;
        self.free_bits[i / 64] |= 1u64 << (i % 64);
    }

    pub(super) fn drop_queued(&mut self, i: usize) {
        self.dequeue(i);
        self.free_slot(i);
    }

    /// A slot is asked for again: a step in the middle of its work starts over.
    pub(super) fn rewind_cursor(&mut self, i: usize) {
        let (s, cursor) = (&self.slot[i], &mut self.cursor[i]);
        if cursor.compact != 0 || (s.kind() == SIFT_MK_TAIL_SHRINK && cursor.active) {
            cursor.rewind |= s.part_id == 0;
        } else {
            *cursor = CMaintCursor::default();
        }
    }
}
