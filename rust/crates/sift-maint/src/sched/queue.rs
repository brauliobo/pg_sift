//! Interior queue state (`MaintQueueState`) owned behind `ShmLock<_, LEVEL_MAINT_SCHED>`:
//! slot allocation, deduplication/coalescing, occupancy-triggered parallel collapse,
//! eviction victim selection, and the 64-entry refused overflow ring.

use std::collections::HashMap;

use sift_shm::Oid;

use crate::sched::heaps::{MaintIndex, MaintSlot, NO_POS, SlotKey};
use crate::sched::tail::{CleanStampStore, TailCursorStore};
use crate::types::{
    COALESCE_OCCUPANCY, DbState, EnqResult, MAINT_COMPACT_L2_REL_CAP, MAINT_L0_WATCHDOG_HITS,
    MAINT_REFUSED_CAP, MAINT_SLOTS, MAX_WORKERS, MaintKind, MaintLive, MaintPhase, MaintReq,
    MaintStats, PacerTier, RelHold, SIFT_REFRESH_BUILDING_FAST, SkipReason, SlotState, WorkerSlot,
};

#[inline]
pub(crate) fn slot_is_building_fast(s: &MaintSlot) -> bool {
    s.kind == MaintKind::DerivedRefresh && (s.refresh_flags & SIFT_REFRESH_BUILDING_FAST) != 0
}

#[derive(Clone, Debug)]
pub(crate) struct RefusedEntry {
    pub req: MaintReq,
    pub tier: PacerTier,
    pub score: u32,
    pub refused_at: i64,
    pub req_seq: u64,
}

/// Queue state protected by `ShmLock<MaintQueueState, LEVEL_MAINT_SCHED>`.
#[derive(Debug)]
pub struct MaintQueueState {
    pub max_slots: usize,
    pub coalesce_occupancy: usize,
    pub naptime_ms: u32,
    pub max_derived_workers: u32,
    pub claim_seq: u32,
    pub spawn_seq: u32,
    pub next_gen: u32,
    pub req_seq: u64,
    pub stats: MaintStats,
    pub slots: Vec<MaintSlot>,
    pub(crate) free_list: Vec<u16>,
    pub(crate) key_index: HashMap<SlotKey, u16>,
    pub queued: Vec<u16>,
    pub claimed: Vec<u16>,
    pub live: Vec<MaintLive>,
    pub queued_tier: [u32; PacerTier::COUNT],
    pub npart_queued: u32,
    pub nqueued_building_fast: u32,
    pub index: MaintIndex,
    pub workers: Vec<WorkerSlot>,
    pub db_states: HashMap<Oid, DbState>,
    pub rel_holds: Vec<RelHold>,
    pub(crate) refused: Vec<RefusedEntry>,
    pub tail_cursors: TailCursorStore,
    pub clean_stamps: CleanStampStore,
}

impl MaintQueueState {
    pub(crate) fn new(max_slots: usize, naptime_ms: u32) -> Self {
        let cap = max_slots.clamp(1, MAINT_SLOTS);
        let mut slots = Vec::with_capacity(cap);
        let mut free_list = Vec::with_capacity(cap);
        for i in 0..cap {
            slots.push(MaintSlot {
                evict_pos: NO_POS,
                ready_pos: NO_POS,
                age_pos: NO_POS,
                ..MaintSlot::default()
            });
            free_list.push((cap - 1 - i) as u16);
        }
        Self {
            max_slots: cap,
            coalesce_occupancy: if cap == MAINT_SLOTS {
                COALESCE_OCCUPANCY
            } else {
                (cap * 3) / 4
            },
            naptime_ms: naptime_ms.max(1),
            max_derived_workers: 1,
            claim_seq: 0,
            spawn_seq: 0,
            next_gen: 0,
            req_seq: 0,
            stats: MaintStats::default(),
            slots,
            free_list,
            key_index: HashMap::new(),
            queued: Vec::new(),
            claimed: Vec::new(),
            live: Vec::new(),
            queued_tier: [0; PacerTier::COUNT],
            npart_queued: 0,
            nqueued_building_fast: 0,
            index: MaintIndex::new(),
            workers: vec![WorkerSlot::default(); MAX_WORKERS],
            db_states: HashMap::new(),
            rel_holds: Vec::new(),
            refused: Vec::new(),
            tail_cursors: TailCursorStore::new(),
            clean_stamps: CleanStampStore::new(),
        }
    }

    pub(crate) fn is_rel_held(&self, db: Oid, rel: Oid) -> bool {
        self.rel_holds
            .iter()
            .any(|h| h.count > 0 && h.db == db && h.rel == rel)
    }

    pub(crate) fn dequeue_slot(&mut self, idx: usize) {
        self.index.remove(&mut self.slots, idx as u16);
        let tier = self.slots[idx].tier;
        self.queued_tier[tier.index()] = self.queued_tier[tier.index()].saturating_sub(1);
        if self.slots[idx]
            .kind
            .is_part_parallel(self.slots[idx].part_id)
        {
            self.npart_queued = self.npart_queued.saturating_sub(1);
        }
        if slot_is_building_fast(&self.slots[idx]) {
            self.nqueued_building_fast = self.nqueued_building_fast.saturating_sub(1);
        }
        let pos = self.slots[idx].active_pos as usize;
        if pos < self.queued.len() {
            self.queued.swap_remove(pos);
            if pos < self.queued.len() {
                let moved = self.queued[pos] as usize;
                self.slots[moved].active_pos = pos as u16;
            }
        }
    }

    pub(crate) fn unclaim_slot(&mut self, idx: usize) {
        let pos = self.slots[idx].active_pos as usize;
        if pos < self.claimed.len() {
            self.claimed.swap_remove(pos);
            self.live.swap_remove(pos);
            if pos < self.claimed.len() {
                let moved = self.claimed[pos] as usize;
                self.slots[moved].active_pos = pos as u16;
            }
        }
    }

    pub(crate) fn requeue_slot(&mut self, idx: usize, not_before: i64) {
        let s = &mut self.slots[idx];
        s.state = SlotState::Queued;
        s.pid = 0;
        s.rerun = false;
        s.inherited_failures = 0;
        s.phase = MaintPhase::Queued;
        s.not_before = s.not_before.max(not_before);
        if s.not_before == 0 {
            s.backoff_hits = 0;
        }
        let pos = self.queued.len() as u16;
        s.active_pos = pos;
        let tier = s.tier;
        let is_part = s.kind.is_part_parallel(s.part_id);
        let is_fast = slot_is_building_fast(s);
        self.queued.push(idx as u16);
        self.queued_tier[tier.index()] += 1;
        if is_part {
            self.npart_queued += 1;
        }
        if is_fast {
            self.nqueued_building_fast += 1;
        }
        self.index.insert(&mut self.slots, idx as u16);
    }

    pub(crate) fn free_slot(&mut self, idx: usize) {
        let key = self.slots[idx].key();
        self.key_index.remove(&key);
        self.slots[idx] = MaintSlot {
            evict_pos: NO_POS,
            ready_pos: NO_POS,
            age_pos: NO_POS,
            ..MaintSlot::default()
        };
        self.free_list.push(idx as u16);
    }

    fn update_slot_sched(
        &mut self,
        idx: usize,
        score: u32,
        tier: PacerTier,
        enqueued_at: i64,
        not_before: i64,
    ) {
        let s = &self.slots[idx];
        let upgrade = score > s.score;
        let was_queued = s.state == SlotState::Queued;
        let reidx =
            was_queued && (upgrade || enqueued_at != s.enqueued_at || not_before != s.not_before);

        if reidx {
            self.index.remove(&mut self.slots, idx as u16);
        }
        if upgrade {
            let old_tier = self.slots[idx].tier;
            self.slots[idx].score = score;
            if was_queued {
                self.queued_tier[old_tier.index()] =
                    self.queued_tier[old_tier.index()].saturating_sub(1);
                self.queued_tier[tier.index()] += 1;
            }
            self.slots[idx].tier = tier;
            self.stats.upgraded += 1;
        }
        self.slots[idx].enqueued_at = enqueued_at;
        self.slots[idx].not_before = not_before;
        if reidx {
            self.index.insert(&mut self.slots, idx as u16);
        }
    }

    fn collapse_slot_to_whole(&mut self, idx: usize) {
        let old_key = self.slots[idx].key();
        let whole_key = SlotKey {
            part_id: 0,
            ..old_key
        };
        if let Some(&dst_u16) = self.key_index.get(&whole_key) {
            let dst = dst_u16 as usize;
            let src_score = self.slots[idx].score;
            let src_tier = self.slots[idx].tier;
            let src_enq = self.slots[idx].enqueued_at;
            let src_nb = self.slots[idx].not_before;
            let src_fd = self.slots[idx].first_due;
            let src_seq = self.slots[idx].slot_seq;
            let src_fail = self.slots[idx].failures;

            let dst_enq = self.slots[dst].enqueued_at.min(src_enq);
            let dst_nb = self.slots[dst].not_before.max(src_nb);
            self.update_slot_sched(dst, src_score, src_tier, dst_enq, dst_nb);
            let d = &mut self.slots[dst];
            d.first_due = d.first_due.min(src_fd);
            d.slot_seq = d.slot_seq.max(src_seq);
            d.failures = d.failures.max(src_fail);
            if d.state == SlotState::Claimed {
                d.rerun = true;
                d.inherited_failures = d.inherited_failures.max(src_fail);
            }
            let kind = d.kind;
            let pid = d.part_id;
            d.cursor.coalesce(kind, pid);
            self.dequeue_slot(idx);
            self.free_slot(idx);
            self.stats.coalesced += 1;
        } else {
            self.key_index.remove(&old_key);
            self.slots[idx].part_id = 0;
            self.key_index.insert(whole_key, idx as u16);
            self.npart_queued = self.npart_queued.saturating_sub(1);
        }
    }

    fn collapse_parallel(&mut self) {
        let candidates: Vec<usize> = self
            .queued
            .iter()
            .copied()
            .map(usize::from)
            .filter(|&i| {
                let s = &self.slots[i];
                s.kind.is_part_parallel(s.part_id) && s.cursor.compact == 0
            })
            .collect();
        for idx in candidates {
            if self.slots[idx].state == SlotState::Queued && self.slots[idx].part_id != 0 {
                self.collapse_slot_to_whole(idx);
            }
        }
    }

    fn push_refused(
        &mut self,
        req: &MaintReq,
        tier: PacerTier,
        score: u32,
        now_us: i64,
        req_seq: u64,
    ) {
        let ds = self.db_states.entry(req.db).or_default();
        ds.db = req.db;
        ds.rescan_needed = true;

        let part = req.effective_part_id();
        if let Some(existing) = self.refused.iter_mut().find(|f| {
            f.req.db == req.db
                && f.req.rel == req.rel
                && f.req.kind == req.kind
                && f.req.prepared_xid == req.prepared_xid
                && f.req.effective_part_id() == part
        }) {
            existing.req_seq = existing.req_seq.max(req_seq);
            return;
        }
        if self.refused.len() >= MAINT_REFUSED_CAP {
            let mut v = 0usize;
            for k in 1..self.refused.len() {
                if self.refused[k].score < self.refused[v].score
                    || (self.refused[k].score == self.refused[v].score
                        && self.refused[k].refused_at < self.refused[v].refused_at)
                {
                    v = k;
                }
            }
            if score < self.refused[v].score {
                return;
            }
            self.refused.remove(v);
        }
        self.refused.push(RefusedEntry {
            req: req.clone(),
            tier,
            score,
            refused_at: now_us,
            req_seq,
        });
    }

    pub(crate) fn requeue_refused(&mut self) {
        while !self.refused.is_empty() && !self.free_list.is_empty() {
            if let Some(entry) = self.refused.pop() {
                let _ = self.enqueue_locked(
                    &entry.req,
                    entry.tier,
                    entry.score,
                    entry.refused_at,
                    entry.req_seq,
                );
            }
        }
    }

    fn horizon_blocks(&self, idx: usize, horizon: u64) -> bool {
        let s = &self.slots[idx];
        let mark = s.unsettled_horizon;
        s.backed_off
            && (s.last_skip == SkipReason::UnsettledDv || mark != 0)
            && (horizon == 0 || mark == 0 || horizon <= mark)
    }

    pub(crate) fn enqueue_locked(
        &mut self,
        req: &MaintReq,
        tier: PacerTier,
        score: u32,
        now_us: i64,
        req_seq: u64,
    ) -> EnqResult {
        let mut eff = req.clone();
        if self.queued.len() + self.claimed.len() >= self.coalesce_occupancy {
            if self.npart_queued > 0 {
                self.collapse_parallel();
            }
            if eff.kind.is_part_parallel(eff.part_id) {
                eff.part_id = 0;
            }
        }

        let mut key = SlotKey {
            db: eff.db,
            rel: eff.rel,
            kind: eff.kind,
            part_id: eff.effective_part_id(),
            prepared_xid: eff.prepared_xid,
        };
        let mut existing = self.key_index.get(&key).copied().map(usize::from);
        if existing.is_none() && key.part_id != 0 {
            let whole = SlotKey { part_id: 0, ..key };
            if let Some(&idx) = self.key_index.get(&whole) {
                eff.part_id = 0;
                key = whole;
                existing = Some(idx as usize);
            }
        }

        if existing.is_none() && eff.kind == MaintKind::CompactL2 && key.part_id != 0 {
            let l2_slots: Vec<usize> = self
                .index
                .rel_map
                .get(&(eff.db, eff.rel))
                .map(|list| {
                    list.iter()
                        .copied()
                        .map(usize::from)
                        .filter(|&i| {
                            let s = &self.slots[i];
                            s.kind == MaintKind::CompactL2
                                && s.state == SlotState::Queued
                                && s.part_id != 0
                                && s.cursor.compact == 0
                                && s.prepared_xid == eff.prepared_xid
                        })
                        .collect()
                })
                .unwrap_or_default();
            if l2_slots.len() >= MAINT_COMPACT_L2_REL_CAP {
                for i in l2_slots {
                    if self.slots[i].state == SlotState::Queued && self.slots[i].part_id != 0 {
                        self.collapse_slot_to_whole(i);
                    }
                }
                eff.part_id = 0;
                key.part_id = 0;
                existing = self.key_index.get(&key).copied().map(usize::from);
            }
        }

        if let Some(idx) = existing {
            return self.coalesce_existing(idx, &eff, tier, score, now_us, req_seq);
        }

        let (idx, res) = if let Some(free_u16) = self.free_list.pop() {
            (free_u16 as usize, EnqResult::Queued)
        } else {
            let Some(victim) = self.index.evict_victim(&self.slots, score) else {
                self.stats.overflowed += 1;
                self.push_refused(&eff, tier, score, now_us, req_seq);
                return EnqResult::Full;
            };
            let vdb = self.slots[victim].db;
            let ds = self.db_states.entry(vdb).or_default();
            ds.db = vdb;
            ds.rescan_needed = true;
            self.dequeue_slot(victim);
            self.free_slot(victim);
            let reused = self.free_list.pop().map_or(victim, usize::from);
            self.stats.evicted += 1;
            (reused, EnqResult::Evicted)
        };

        self.key_index.insert(key, idx as u16);
        let s = &mut self.slots[idx];
        s.db = eff.db;
        s.rel = eff.rel;
        s.kind = eff.kind;
        s.tier = tier;
        s.score = score;
        s.part_id = eff.effective_part_id();
        s.prepared_xid = eff.prepared_xid;
        s.base_rel = eff.base_rel;
        s.refresh_flags = eff.refresh_flags;
        s.enqueued_at = now_us;
        s.first_due = now_us;
        s.slot_seq = req_seq;
        let init_nb = if eff.wake_backoff { 0 } else { eff.not_before };
        self.requeue_slot(idx, init_nb);
        self.stats.enqueued += 1;
        res
    }

    fn coalesce_existing(
        &mut self,
        idx: usize,
        eff: &MaintReq,
        tier: PacerTier,
        score: u32,
        now_us: i64,
        req_seq: u64,
    ) -> EnqResult {
        let unsettled_wait = self.horizon_blocks(idx, eff.horizon)
            && score <= self.slots[idx].score
            && self.slots[idx].part_id == eff.part_id;
        if eff.kind == MaintKind::DerivedRefresh {
            let was_fast = self.slots[idx].state == SlotState::Queued
                && slot_is_building_fast(&self.slots[idx]);
            self.slots[idx].refresh_flags |= eff.refresh_flags;
            if self.slots[idx].base_rel == 0 && eff.base_rel != 0 {
                self.slots[idx].base_rel = eff.base_rel;
            }
            if self.slots[idx].state == SlotState::Queued
                && !was_fast
                && slot_is_building_fast(&self.slots[idx])
            {
                self.nqueued_building_fast += 1;
            }
        }
        let s = &mut self.slots[idx];
        s.slot_seq = s.slot_seq.max(req_seq);
        self.stats.coalesced += 1;
        s.tally.coalesced = s.tally.coalesced.saturating_add(1);
        let tier_up = score > s.score && tier < s.tier;
        let mut res = if tier_up {
            EnqResult::Upgraded
        } else {
            EnqResult::Coalesced
        };
        let mut nb = s.not_before;
        if s.state == SlotState::Queued && nb > now_us && s.failures == 0 {
            if (tier_up || eff.wake_backoff)
                && !(s.kind == MaintKind::DerivedRefresh && s.backed_off)
                && !unsettled_wait
            {
                nb = 0;
                s.backoff_hits = 0;
                res = EnqResult::Upgraded;
            } else if s.kind.is_l0_drain() {
                s.backoff_hits = s.backoff_hits.saturating_add(1);
                if s.backoff_hits >= MAINT_L0_WATCHDOG_HITS {
                    nb = 0;
                    s.backoff_hits = 0;
                    res = EnqResult::Upgraded;
                }
            }
        } else if s.state == SlotState::Queued && nb <= now_us {
            nb = 0;
            s.backoff_hits = 0;
        }
        if eff.not_before > nb && !tier_up && !eff.wake_backoff {
            nb = eff.not_before;
        }
        let enq_at = s.enqueued_at;
        self.update_slot_sched(idx, score, tier, enq_at, nb);
        let s = &mut self.slots[idx];
        if s.state == SlotState::Claimed {
            s.rerun = true;
        }
        let kind = s.kind;
        let pid = s.part_id;
        s.cursor.coalesce(kind, pid);
        res
    }
}
