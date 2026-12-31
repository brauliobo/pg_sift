//! How a request enters the queue: as new work, as part of work that waits already, or in the place of lesser work.

use super::request::CMaintReq;
use super::state::{MaintState, Refused, key_hash};
use crate::maint_shm_consts::{
    SIFT_ENQ_COALESCED, SIFT_ENQ_EVICTED, SIFT_ENQ_FULL, SIFT_ENQ_QUEUED, SIFT_ENQ_UPGRADED, SIFT_SKIP_UNSETTLED_DV,
};
use crate::shm_defer::{
    SIFT_MAINT_COALESCE_OCCUPANCY, SIFT_MAINT_COMPACT_L2_REL_CAP, SIFT_MAINT_L0_WATCHDOG_HITS, SIFT_MAINT_REFUSED,
    SIFT_MK_COMPACT_L2_UINT as SIFT_MK_COMPACT_L2, SIFT_MK_TAIL_SHRINK, is_l0_drain, part_parallel,
};
use crate::types::MAINT_SLOTS;
use sift_abi::pg::USECS_PER_SEC;
use sift_host::pg_consts::{SIFT_MK_COMPACT_PART, SIFT_MK_DERIVED_REFRESH, SIFT_SKIP_STANDBY_STREAM};

/// A request with its place in the order: its tier, its score, since when it waits and its number.
#[derive(Copy, Clone, Debug)]
pub(super) struct Entry {
    pub req: CMaintReq,
    pub tier: u32,
    pub score: u32,
    pub heat: u32,
    pub at: i64,
    pub seq: u64,
}

/// A change of the place of a slot in the order.
struct Place {
    score: u32,
    tier: u32,
    enqueued_at: i64,
    not_before: i64,
}

impl MaintState {
    /// Adds a request for a relation that was read `heat` times.
    pub fn enqueue(&mut self, req: &CMaintReq, heat: u32, now: i64) -> u32 {
        let tier = req.tier();
        self.req_seq += 1;
        self.enqueue_entry(Entry { req: *req, tier, score: req.score(tier, heat), heat, at: now, seq: self.req_seq })
    }

    /// Whether a waiting request already asks for all that this one does.
    pub(super) fn covers(&self, r: &CMaintReq, heat: u32, now: i64) -> bool {
        if self.rel_held(r.db, r.rel) {
            return false;
        }
        let Some(i) = self.find_or_whole(r) else { return false };
        let s = &self.slot[i];
        let may_wait = !is_l0_drain(r.kind) && (!r.wake_backoff || self.waits_for_horizon(i, r.horizon));
        !self.cursor[i].active
            && (s.is_queued() || (s.is_claimed() && s.rerun))
            && s.score >= r.score(r.tier(), heat)
            && (s.part_id == 0 || s.part_id == r.part_id)
            && r.not_before <= s.not_before
            && (may_wait || s.not_before <= now)
    }

    fn find_or_whole(&self, r: &CMaintReq) -> Option<usize> {
        self.find(r).or_else(|| self.find_whole(r).filter(|_| part_parallel(r.kind, r.part_id)))
    }

    /// Whether the slot failed on rows that are still visible to some snapshot at `horizon`.
    fn waits_for_horizon(&self, i: usize, horizon: u64) -> bool {
        let (s, mark) = (&self.slot[i], self.unsettled_horizon[i]);
        s.backed_off
            && (u32::from(s.last_skip) == SIFT_SKIP_UNSETTLED_DV || mark != 0)
            && (horizon == 0 || mark == 0 || horizon <= mark)
    }

    /// When work that was just done may run again.
    pub(super) fn debounce(&self, i: usize, now: i64) -> i64 {
        let s = &self.slot[i];
        match s.kind() {
            SIFT_MK_DERIVED_REFRESH => self.part_key[i].refresh().debounce(now),
            SIFT_MK_TAIL_SHRINK => {
                let r = self.recent_of(s.db, s.rel, s.kind());
                let until = r.at.wrapping_add(60 * USECS_PER_SEC);
                if r.skip == SIFT_SKIP_STANDBY_STREAM && r.is_of(s.db, s.rel, s.kind()) && until > now {
                    until
                } else {
                    0
                }
            }
            _ => 0,
        }
    }

    fn move_slot(&mut self, i: usize, to: &Place) {
        let s = &self.slot[i];
        let upgrade = to.score > s.score;
        let moves = s.is_queued() && (upgrade || to.enqueued_at != s.enqueued_at || to.not_before != s.not_before);
        if moves {
            self.unindex(i);
        }
        let s = &mut self.slot[i];
        if upgrade {
            if s.is_queued() {
                self.queued_tier[usize::from(s.tier)] -= 1;
                self.queued_tier[to.tier as usize] += 1;
            }
            s.score = to.score;
            s.tier = to.tier as u8;
            self.stats.upgraded += 1;
        }
        s.enqueued_at = to.enqueued_at;
        s.not_before = to.not_before;
        if moves {
            self.index(i);
        }
    }

    /// Turns a queued request for one partition into one for the whole relation.
    fn widen(&mut self, i: usize) {
        let s = self.slot[i];
        let whole = CMaintReq {
            db: s.db,
            rel: s.rel,
            kind: s.kind(),
            prepared_xid: self.prepared_xid[i],
            ..Default::default()
        };
        let Some(j) = self.find(&whole) else {
            self.unhash(i);
            self.slot[i].part_id = 0;
            self.take_slot(i, key_hash(&whole));
            self.npart_queued -= 1;
            return;
        };
        let d = self.slot[j];
        let (enqueued_at, not_before) = (d.enqueued_at.min(s.enqueued_at), d.not_before.max(s.not_before));
        self.move_slot(j, &Place { score: s.score, tier: s.tier(), enqueued_at, not_before });
        self.first_due[j] = self.first_due[j].min(self.first_due[i]);
        self.slot_seq[j] = self.slot_seq[j].max(self.slot_seq[i]);
        let d = &mut self.slot[j];
        d.failures = d.failures.max(s.failures);
        if !d.is_queued() {
            d.rerun = true;
            d.inherited_failures = d.inherited_failures.max(s.failures);
        }
        self.rewind_cursor(j);
        self.drop_queued(i);
        self.stats.coalesced += 1;
    }

    fn widen_all(&mut self) {
        for i in self.queued().to_vec().into_iter().rev().map(usize::from) {
            let s = &self.slot[i];
            if s.is_queued() && part_parallel(s.kind(), s.part_id) && self.cursor[i].compact == 0 {
                self.widen(i);
            }
        }
    }

    /// The queued jobs that compact partitions of a relation a second time.
    fn second_compactions(&self, r: &CMaintReq) -> Vec<usize> {
        self.of_rel(r.db, r.rel).filter(|&i| self.slot[i].kind() == SIFT_MK_COMPACT_L2).collect()
    }

    /// A first compaction makes the second one of the same partition useless.
    fn drop_second_compactions(&mut self, r: &CMaintReq) {
        for i in self.second_compactions(r) {
            let part = self.slot[i].part_id;
            if self.cursor[i].compact == 0 && (part == r.part_id || part == 0 || r.part_id == 0) {
                self.drop_queued(i);
            }
        }
    }

    /// Whether the relation has so many second compactions that one for all of it is better. Joins those there are.
    fn join_second_compactions(&mut self, r: &CMaintReq) -> bool {
        let mut parts = self.second_compactions(r);
        parts.retain(|&i| self.slot[i].part_id != 0 && self.prepared_xid[i] == r.prepared_xid);
        if (parts.len() as u32) < SIFT_MAINT_COMPACT_L2_REL_CAP {
            return false;
        }
        for i in parts {
            if self.cursor[i].compact == 0 {
                self.widen(i);
            }
        }
        true
    }

    pub(super) fn enqueue_entry(&mut self, mut e: Entry) -> u32 {
        let r = &mut e.req;
        if r.kind == SIFT_MK_COMPACT_PART {
            self.drop_second_compactions(r);
        }
        if self.occupancy() >= SIFT_MAINT_COALESCE_OCCUPANCY {
            if self.npart_queued > 0 {
                self.widen_all();
            }
            if part_parallel(r.kind, r.part_id) {
                r.part_id = 0;
            }
        }
        let mut at = self.find(r);
        if at.is_none() && part_parallel(r.kind, r.part_id) {
            at = self.find_whole(r);
            if at.is_some() || (r.kind == SIFT_MK_COMPACT_L2 && self.join_second_compactions(r)) {
                r.part_id = 0;
                at = self.find(r);
            }
        }
        match at {
            Some(i) => self.join_slot(i, e),
            None => self.add(&e),
        }
    }

    fn join_slot(&mut self, i: usize, mut e: Entry) -> u32 {
        let r = &mut e.req;
        let mut delay_shorter = false;
        if r.kind == SIFT_MK_DERIVED_REFRESH {
            let (before, was_fast) = (self.part_key[i].refresh(), self.is_building_fast(i));
            let merged = before.merge(r.part_key.refresh());
            delay_shorter = merged.delay_ms.cast_unsigned() < before.delay_ms.cast_unsigned();
            r.part_key.set_refresh(merged);
            self.part_key[i] = r.part_key;
            let now_fast = self.slot[i].is_queued() && !was_fast && self.is_building_fast(i);
            self.nqueued_building_fast += u32::from(now_fast);
            r.wake_backoff |= merged.is_ready();
            e.score = if self.slot[i].quanta == 0 { r.score(e.tier, e.heat) } else { super::request::score(e.tier, 0) };
        }
        self.slot_seq[i] = self.slot_seq[i].max(e.seq);
        self.stats.coalesced += 1;
        self.tally[i].coalesced += 1;
        let (r, now) = (&e.req, e.at);
        let stays = self.waits_for_horizon(i, r.horizon);
        let s = &mut self.slot[i];
        let is_refresh = s.kind() == SIFT_MK_DERIVED_REFRESH;
        let tier_up = e.score > s.score && e.tier < s.tier();
        let stays = stays && e.score <= s.score && s.part_id == r.part_id;
        let mut upgraded = tier_up;
        if s.part_id != r.part_id {
            s.part_id = 0;
        }
        let mut not_before = s.not_before;
        if s.is_queued() && not_before <= now {
            not_before = 0;
            s.backoff_hits = 0;
        } else if s.is_queued() && s.failures == 0 {
            if (tier_up || r.wake_backoff) && !(is_refresh && s.backed_off) && !stays {
                not_before = 0;
            } else if is_refresh && !s.backed_off && delay_shorter {
                not_before = not_before.min(r.part_key.refresh().debounce(now));
            } else if is_l0_drain(s.kind()) {
                s.backoff_hits = s.backoff_hits.saturating_add(1);
                if s.backoff_hits >= SIFT_MAINT_L0_WATCHDOG_HITS {
                    not_before = 0;
                }
            }
            upgraded |= not_before < s.not_before;
            if not_before == 0 {
                s.backoff_hits = 0;
            }
        }
        if !tier_up && !r.wake_backoff {
            not_before = not_before.max(r.not_before);
        }
        let enqueued_at = s.enqueued_at;
        self.move_slot(i, &Place { score: e.score, tier: e.tier, enqueued_at, not_before });
        self.slot[i].rerun = self.slot[i].is_claimed();
        self.rewind_cursor(i);
        if upgraded { SIFT_ENQ_UPGRADED } else { SIFT_ENQ_COALESCED }
    }

    fn add(&mut self, e: &Entry) -> u32 {
        let r = &e.req;
        let full = self.occupancy() as usize == MAINT_SLOTS;
        let free = if full { self.evict_victim(e.score) } else { self.first_free() };
        let Some(i) = free else {
            self.stats.overflowed += 1;
            self.refuse(e);
            return SIFT_ENQ_FULL;
        };
        if full {
            self.mark_rescan(self.slot[i].db);
            self.drop_queued(i);
            self.stats.evicted += 1;
        }
        self.take_slot(i, key_hash(r));
        self.slot_seq[i] = e.seq;
        self.prepared_xid[i] = r.prepared_xid;
        self.part_key[i] = r.part_key;
        self.first_due[i] = e.at;
        let s = &mut self.slot[i];
        (s.db, s.rel, s.kind, s.part_id) = (r.db, r.rel, r.kind as u8, r.part_id);
        (s.tier, s.score, s.enqueued_at) = (e.tier as u8, e.score, e.at);
        let not_before = if r.wake_backoff { 0 } else { r.not_before.max(self.debounce(i, e.at)) };
        self.requeue(i, not_before);
        self.stats.enqueued += 1;
        #[cfg(feature = "testing")]
        self.watch.enqueued(r);
        if full { SIFT_ENQ_EVICTED } else { SIFT_ENQ_QUEUED }
    }

    /// Remembers a request that found the queue full, in the place of a lesser one when there are too many.
    fn refuse(&mut self, e: &Entry) {
        let r = &e.req;
        self.mark_rescan(r.db);
        let n = self.nrefused as usize;
        let known = &mut self.refused[..n];
        if let Some(f) = known.iter_mut().find(|f| f.is_for(r)) {
            f.req_seq = f.req_seq.max(e.seq);
            return;
        }
        if n == SIFT_MAINT_REFUSED {
            let least = (0..n).min_by_key(|&k| (known[k].score, known[k].refused_at)).unwrap_or(0);
            if e.score < known[least].score {
                return;
            }
            known[least..].rotate_left(1);
            self.nrefused -= 1;
        }
        self.refused[self.nrefused as usize] = Refused {
            db: r.db,
            rel: r.rel,
            kind: r.kind as u8,
            tier: e.tier as u8,
            score: e.score,
            part_id: r.part_id,
            refused_at: e.at,
            req_seq: e.seq,
            prepared_xid: r.prepared_xid,
            part_key: r.part_key,
        };
        self.nrefused += 1;
    }

    pub(super) fn requeue_refused(&mut self) {
        while self.nrefused > 0 && self.first_free().is_some() {
            self.nrefused -= 1;
            let f = self.refused[self.nrefused as usize];
            let req = CMaintReq {
                db: f.db,
                rel: f.rel,
                kind: u32::from(f.kind),
                tier: i32::from(f.tier),
                part_id: f.part_id,
                prepared_xid: f.prepared_xid,
                part_key: f.part_key,
                ..CMaintReq::default()
            };
            let tier = u32::from(f.tier);
            self.enqueue_entry(Entry { req, tier, score: f.score, heat: 0, at: f.refused_at, seq: f.req_seq });
        }
    }
}
