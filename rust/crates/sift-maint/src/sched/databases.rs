//! Per database: its queued slots, its backoff after a failed connection, and the pauses of its relations.

use super::pick::Pick;
use super::request::{CMaintReq, TIER_P1};
use super::state::MaintState;
use crate::maint_shm_consts::SIFT_SKIP_DB_CONNECT_BACKOFF;
use crate::sched_abi_types::{CMaintDbState, CMaintRelHold};
use crate::shm_defer::{
    SIFT_MAINT_COALESCE_OCCUPANCY, SIFT_MAINT_CONNECT_BACKOFF_MAX_US, SIFT_MAINT_CONNECT_BACKOFF_US,
};
use crate::types::PacerTier;
use sift_host::pg_consts::{PICK_BEST, SIFT_MK_SLAB_FLUSH, SIFT_SKIP_NONE, SIFT_SKIP_STANDBY_STREAM};
use sift_shm::fmix32;

pub(super) const DB_DIR_CAP: usize = 2048;
pub(super) const DB_DIR_HASH: usize = 2 * DB_DIR_CAP;
pub(super) const DB_DIR_WORDS: usize = DB_DIR_CAP / 64;
pub(super) const DBSTATE_CAP: usize = 1024;
pub(super) const DBSTATE_HASH: usize = 2 * DBSTATE_CAP;

/// The queued slots of one database.
#[derive(Copy, Clone, Debug, Default)]
pub struct DbDir {
    pub db: u32,
    pub count: u32,
    pub cold_count: u32,
    pub tier_count: [u32; PacerTier::COUNT],
    pub head: i32,
}

impl DbDir {
    fn of(db: u32) -> Self {
        Self { db, head: -1, ..Self::default() }
    }

    /// Makes `i` the first slot and gives the one that was.
    pub(super) fn push(&mut self, i: usize, tier: u8, cold: bool) -> Option<usize> {
        self.count += 1;
        self.cold_count += u32::from(cold);
        self.tier_count[usize::from(tier)] += 1;
        usize::try_from(core::mem::replace(&mut self.head, i as i32)).ok()
    }

    pub(super) fn set_head(&mut self, head: i32) {
        self.head = head;
    }

    /// Counts one slot less and tells whether none is left.
    pub(super) fn remove(&mut self, tier: u8, cold: bool) -> bool {
        self.count -= 1;
        self.cold_count -= u32::from(cold);
        self.tier_count[usize::from(tier)] -= 1;
        self.count == 0
    }
}

/// Finds `db` in an open-addressed table: its place, or the empty place where it belongs.
fn probe(table: &[i16], db: u32, db_of: impl Fn(usize) -> u32) -> usize {
    let mask = table.len() - 1;
    let mut p = fmix32(db) as usize & mask;
    while usize::try_from(table[p]).is_ok_and(|i| db_of(i) != db) {
        p = (p + 1) & mask;
    }
    p
}

fn remove_at(table: &mut [i16], mut hole: usize, db_of: impl Fn(usize) -> u32) {
    let mask = table.len() - 1;
    let mut p = (hole + 1) & mask;
    while let Ok(i) = usize::try_from(table[p]) {
        let home = fmix32(db_of(i)) as usize & mask;
        if (p.wrapping_sub(home) & mask) >= (p.wrapping_sub(hole) & mask) {
            table[hole] = table[p];
            hole = p;
        }
        p = (p + 1) & mask;
    }
    table[hole] = -1;
}

fn blocks(e: &CMaintDbState, now: i64) -> bool {
    e.holds > 0 || e.until > now
}

fn keeps_work(e: &CMaintDbState) -> bool {
    e.rescan_needed || e.tail_deferred
}

impl MaintState {
    fn dir_place(&self, db: u32) -> usize {
        probe(&self.db_dir_hash, db, |i| self.db_dir[i].db)
    }

    pub(super) fn dir_of(&self, db: u32) -> Option<&DbDir> {
        usize::try_from(self.db_dir_hash[self.dir_place(db)]).ok().map(|i| &self.db_dir[i])
    }

    /// Whether every queued slot is in the list of its database.
    pub(super) fn dirs_complete(&self) -> bool {
        self.db_dir_overflow == 0
    }

    pub(super) fn of_dir(&self, dir: Option<&DbDir>) -> impl Iterator<Item = usize> {
        self.chain(dir.map_or(-1, |d| d.head), |s| s.db_next)
    }

    pub(super) fn db_dir_acquire(&mut self, db: u32) -> Option<usize> {
        let p = self.dir_place(db);
        if let Ok(i) = usize::try_from(self.db_dir_hash[p]) {
            return Some(i);
        }
        let w = self.db_dir_free.iter().position(|&word| word != 0)?;
        let i = w * 64 + self.db_dir_free[w].trailing_zeros() as usize;
        self.db_dir_free[w] &= self.db_dir_free[w] - 1;
        self.db_dir[i] = DbDir::of(db);
        self.db_dir_hash[p] = i as i16;
        Some(i)
    }

    pub(super) fn db_dir_release(&mut self, i: usize) {
        let hole = self.dir_place(self.db_dir[i].db);
        let dirs = &self.db_dir;
        remove_at(&mut self.db_dir_hash, hole, |i| dirs[i].db);
        self.db_dir[i] = DbDir::of(0);
        self.db_dir_free[i / 64] |= 1u64 << (i % 64);
    }

    fn state_place(&self, db: u32) -> usize {
        probe(&self.dbstate_hash, db, |i| self.dbstate[i].db)
    }

    fn state_index(&self, db: u32) -> Option<usize> {
        if self.dbstate_active == 0 || db == 0 {
            return None;
        }
        usize::try_from(self.dbstate_hash[self.state_place(db)]).ok()
    }

    pub(super) fn db_blocked(&self, db: u32, now: i64) -> bool {
        self.state_index(db).is_some_and(|i| blocks(&self.dbstate[i], now))
    }

    pub(super) fn blocked_dbs(&self, now: i64) -> impl Iterator<Item = u32> {
        let known = if self.dbstate_active > 0 { &self.dbstate[..] } else { &[] };
        known.iter().filter(move |e| e.db != 0 && blocks(e, now)).map(|e| e.db)
    }

    fn state_drop(&mut self, i: usize) {
        let hole = self.state_place(self.dbstate[i].db);
        let states = &self.dbstate;
        remove_at(&mut self.dbstate_hash, hole, |i| states[i].db);
        self.dbstate_active -= 1;
        self.dbstate[i].db = 0;
    }

    /// The entry of `db`. A new one may take the place of one that holds nothing.
    fn state_of(&mut self, db: u32) -> Option<&mut CMaintDbState> {
        if db == 0 {
            return None;
        }
        if let Some(i) = self.state_index(db) {
            return Some(&mut self.dbstate[i]);
        }
        let i = self.dbstate.iter().position(|e| e.db == 0).or_else(|| {
            let spare = self.dbstate.iter().enumerate().filter(|(_, e)| e.holds == 0);
            spare.min_by_key(|(_, e)| (keeps_work(e), e.until)).map(|(i, _)| i)
        })?;
        if self.dbstate[i].db != 0 {
            self.state_drop(i);
        }
        self.dbstate[i] = CMaintDbState { db, ..CMaintDbState::default() };
        let p = self.state_place(db);
        self.dbstate_hash[p] = i as i16;
        self.dbstate_active += 1;
        Some(&mut self.dbstate[i])
    }

    fn forget_backoff(&mut self, i: usize) {
        let e = &mut self.dbstate[i];
        e.backoff_us = 0;
        e.until = 0;
        if e.holds == 0 && !keeps_work(e) {
            self.state_drop(i);
        }
    }

    pub fn db_connect_failed(&mut self, now: i64, db: u32) {
        let Some(e) = self.state_of(db) else { return };
        e.backoff_us = match e.backoff_us {
            0 => SIFT_MAINT_CONNECT_BACKOFF_US,
            us => us.saturating_mul(2).min(SIFT_MAINT_CONNECT_BACKOFF_MAX_US),
        };
        e.until = now.wrapping_add(i64::from(e.backoff_us));
        for i in self.queued_of_db(db) {
            self.slot[i].last_skip = SIFT_SKIP_DB_CONNECT_BACKOFF as u8;
        }
    }

    /// The queued slots of a database, in a list that stays valid while they leave the queue.
    pub(super) fn queued_of_db(&self, db: u32) -> Vec<usize> {
        if self.dirs_complete() {
            return self.of_dir(self.dir_of(db)).collect();
        }
        self.queued().iter().rev().map(|&i| usize::from(i)).filter(|&i| self.slot[i].db == db).collect()
    }

    pub fn db_connected(&mut self, db: u32) {
        if let Some(i) = self.state_index(db) {
            self.forget_backoff(i);
        }
    }

    /// Keeps workers away from `db` until it is released. False when there is no room to remember it.
    pub fn db_hold(&mut self, db: u32) -> bool {
        self.state_of(db).map(|e| e.holds += 1).is_some()
    }

    pub fn db_release(&mut self, db: u32) {
        let Some(i) = self.state_index(db).filter(|&i| self.dbstate[i].holds > 0) else { return };
        self.dbstate[i].holds -= 1;
        if self.dbstate[i].holds == 0 {
            self.forget_backoff(i);
        }
    }

    /// Pauses maintenance of a relation for the process `pid`.
    pub fn rel_hold(&mut self, db: u32, rel: u32, pid: i32, procno: i32) -> bool {
        if db == 0 || rel == 0 {
            return false;
        }
        if let Some(h) = self.hold_of(db, rel, pid) {
            h.count += 1;
            h.procno = procno;
            return true;
        }
        let Some(h) = self.rel_holds.iter_mut().find(|h| h.count == 0) else { return false };
        *h = CMaintRelHold { db, rel, pid, procno, count: 1, pad: 0 };
        self.rel_holds_active += 1;
        true
    }

    pub fn rel_release(&mut self, db: u32, rel: u32, pid: i32) {
        let Some(h) = self.hold_of(db, rel, pid) else { return };
        h.count -= 1;
        if h.count == 0 {
            *h = CMaintRelHold::default();
            self.rel_holds_active -= 1;
        }
    }

    fn hold_of(&mut self, db: u32, rel: u32, pid: i32) -> Option<&mut CMaintRelHold> {
        self.rel_holds.iter_mut().find(|h| h.count > 0 && h.db == db && h.rel == rel && h.pid == pid)
    }

    pub(super) fn holds(&self) -> impl Iterator<Item = &CMaintRelHold> {
        let known = if self.rel_holds_active > 0 { &self.rel_holds[..] } else { &[] };
        known.iter().filter(|h| h.count > 0)
    }

    pub fn rel_held(&self, db: u32, rel: u32) -> bool {
        self.holds().any(|h| h.db == db && h.rel == rel)
    }

    pub fn rel_claimed(&self, db: u32, rel: u32) -> bool {
        self.claimed_slots().any(|s| s.is_of(db, rel))
    }

    /// Whether `rel` has other work of this kind, or a flush, than that on the partition `skip`.
    pub fn rel_has_other(&self, db: u32, rel: u32, kind: u32, skip: u64) -> bool {
        let other = |kind_of: u32| kind_of == kind || kind_of == SIFT_MK_SLAB_FLUSH;
        self.of_rel(db, rel).map(|i| &self.slot[i]).any(|s| other(s.kind()) && (skip == 0 || s.part_id != skip))
            || self.claimed_slots().any(|s| s.is_of(db, rel) && other(s.kind()) && s.part_id != skip)
    }

    pub fn db_workers(&self, db: u32) -> i32 {
        self.worker.iter().filter(|w| w.state != 0 && w.db == db).count() as i32
    }

    pub fn mark_rescan(&mut self, db: u32) {
        self.rescan_needed = true;
        if let Some(e) = self.state_of(db) {
            e.rescan_needed = true;
        }
    }

    /// Forgets that `db` must be scanned again. Gives whether it was so.
    pub(super) fn clear_rescan(&mut self, db: u32) -> bool {
        let found = self.state_index(db).filter(|&i| self.dbstate[i].rescan_needed);
        if let Some(i) = found {
            let e = &mut self.dbstate[i];
            e.rescan_needed = false;
            if e.holds == 0 && e.backoff_us == 0 && !e.tail_deferred {
                self.state_drop(i);
            }
        }
        found.is_some()
    }

    pub(super) fn any_rescan(&self) -> bool {
        self.dbstate_active > 0 && self.dbstate.iter().any(|e| e.rescan_needed)
    }

    pub(super) fn has_room_for_rescan(&self) -> bool {
        self.rescan_needed && self.nrefused == 0 && self.occupancy() < SIFT_MAINT_COALESCE_OCCUPANCY
    }

    /// Whether the caller shall scan `db` now for work that was refused.
    pub fn take_rescan(&mut self, db: u32) -> bool {
        if !self.has_room_for_rescan() {
            return false;
        }
        let found = self.clear_rescan(db);
        let any = self.any_rescan();
        if found || !any {
            self.rescan_needed = any;
        }
        found || !any
    }

    /// A standby keeps the tail of a relation of `db`. True for the first such note.
    pub fn mark_tail_deferred(&mut self, db: u32) -> bool {
        if db == 0 {
            return false;
        }
        let first = !self.tail_deferred;
        self.tail_deferred = true;
        if let Some(e) = self.state_of(db) {
            e.tail_deferred = true;
        }
        first
    }

    /// The standby is gone: the databases whose tails waited are scanned again.
    pub fn promote_tail_deferred(&mut self) {
        if !self.tail_deferred {
            return;
        }
        self.tail_deferred = false;
        for e in self.dbstate.iter_mut().filter(|e| e.db != 0 && e.tail_deferred) {
            e.tail_deferred = false;
            e.rescan_needed = true;
        }
        self.rescan_needed = self.any_rescan();
        for r in self.recent.iter_mut().filter(|r| r.skip == SIFT_SKIP_STANDBY_STREAM) {
            r.skip = SIFT_SKIP_NONE;
        }
    }

    pub fn tail_deferred(&self) -> bool {
        self.tail_deferred
    }

    pub(super) fn next_rescan(&self, now: i64, skip: u32) -> Option<u32> {
        if !self.has_room_for_rescan() || self.dbstate_active == 0 {
            return None;
        }
        let waits =
            |e: &&CMaintDbState| e.rescan_needed && e.db != skip && !blocks(e, now) && self.db_workers(e.db) == 0;
        self.dbstate.iter().find(waits).map(|e| e.db)
    }

    pub fn has_work(&self, db: u32, allow_cold: bool, now: i64, max_derived: i32) -> bool {
        self.pick(&Pick { db, allow_cold, now, mode: PICK_BEST, max_derived, ..Pick::default() }, None).is_some()
    }

    pub fn is_idle(&self) -> bool {
        self.occupancy() == 0 && self.active_workers == 0 && !self.rescan_needed
    }

    pub fn request_seq(&self) -> u64 {
        self.req_seq
    }

    /// Whether the queued requests of a tier are all served, or those of this database.
    pub(super) fn tier_drained(&self, db: u32, tier: u8) -> bool {
        let tier = usize::from(tier);
        self.queued_tier[tier] == 0 || self.dir_of(db).is_none_or(|d| d.tier_count[tier] == 0)
    }

    pub(super) fn is_cold(&self, i: usize) -> bool {
        self.slot[i].tier() > TIER_P1
    }

    pub(super) fn find_whole(&self, r: &CMaintReq) -> Option<usize> {
        self.find(&r.whole())
    }
}
