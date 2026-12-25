#![forbid(unsafe_code)]

//! Format 1 `sift_table` VACUUM batch, tombstone-chain reclamation,
//! maintenance-worker loop state, rewrite copy filter, and concurrent index
//! validation TID set (`src/table/f1/vac_pg.c`).

use crate::relcache::{
    F1AutoDefragTickInput, F1AutoDefragWatermark, F1CopyKeepAction, classify_copy_row,
    eval_auto_defrag_tick, pass_found_work, vac_runs_room,
};

pub const SIFT_TBL_REC_DEAD: u16 = 0x0001;
pub const SIFT_TBL_DEL_NONE: i32 = 0;
pub const SIFT_TBL_DEL_SELF: i32 = 1;
pub const SIFT_TBL_DEL_INPROGRESS: i32 = 2;
pub const SIFT_TBL_DEL_DELETED: i32 = 3;
pub const SIFT_TBL_DEL_UPDATED: i32 = 4;
pub const SIFT_TOMB_DELETE: u16 = 1;
pub const SIFT_TOMB_UPDATE: u16 = 2;
pub const SIFT_TOMB_LOCK: u16 = 3;
pub const SIFT_TOMB_HOT: u16 = 0x0001;
pub use sift_abi::pg::FROZEN_XID;
pub const SIFT_SB_PAGES: u64 = 256;
pub const SIFT_TID_BYTES: u64 = 6;
pub const SIFT_RUN_BYTES: u64 = 16;
pub const DEFRAG_TRIES: i32 = 20;
pub const DEFRAG_IDLE_TRIES: i32 = 3;
pub const DEFRAG_RELOCATE_BYTES: u64 = 32 << 20;

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct F1DelLookup {
    pub state: i32,
    pub xid: u32,
    pub hot: bool,
    pub succ: u64,
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct F1TombView {
    pub key: u64,
    pub xid: u32,
    pub cid: u32,
    pub succ: u64,
    pub kind: u16,
    pub flags: u16,
}

/// Oracle for PostgreSQL XID status & tombstone lookups used by VACUUM.
pub trait F1VacOracle {
    fn xid_did_commit(&mut self, xid: u32) -> bool;
    fn xid_aborted(&mut self, xid: u32) -> bool;
    fn xid_in_progress(&mut self, xid: u32) -> bool;
    fn xid_is_current(&mut self, xid: u32) -> bool;
    fn del_state(&mut self, key: u64) -> F1DelLookup;
    fn hot_member(&mut self, key: u64) -> bool;
}

/// Outcome of evaluating one write-buffer record during `vacuum_page`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum WbufRecAction {
    Unchanged,
    MarkDead,
    FreezeXmin,
}

/// Outcome of `tomb_keep` on a single tombstone entry.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum TombKeepAction {
    Drop,
    KeepUnchanged,
    KeepRewrite { new_succ: u64 },
}

/// Full Format 1 VACUUM batch & counters state (`VacState`).
#[derive(Clone, Debug)]
pub struct F1VacBatch {
    pub oldest: u32,
    pub newest_kept: u32,
    pub live: f64,
    pub dead: f64,
    pub group_dead: f64,
    pub budget: u64,
    pub sb_lo: u32,
    pub sb_hi: u32,
    pub removed: u64,
    pub batches: i32,
    pub cleared: i64,
    pub dead_tids: Vec<u64>,
    pub redirects: Vec<u64>,
    pub passed: Vec<u64>,
    pub dead_runs: Vec<(u64, u64)>,
}

impl F1VacBatch {
    #[must_use]
    pub fn new(oldest: u32, budget: u64) -> Self {
        Self {
            oldest,
            newest_kept: oldest,
            live: 0.0,
            dead: 0.0,
            group_dead: 0.0,
            budget,
            sb_lo: u32::MAX,
            sb_hi: 0,
            removed: 0,
            batches: 0,
            cleared: 0,
            dead_tids: Vec::new(),
            redirects: Vec::new(),
            passed: Vec::new(),
            dead_runs: Vec::new(),
        }
    }

    pub fn note_xid(&mut self, xid: u32) {
        if xid_is_normal(xid) && xid_precedes(xid, self.newest_kept) {
            self.newest_kept = xid;
        }
    }

    #[must_use]
    pub fn del_removable(&self, del: &F1DelLookup) -> bool {
        (del.state == SIFT_TBL_DEL_DELETED || del.state == SIFT_TBL_DEL_UPDATED)
            && xid_precedes(del.xid, self.oldest)
    }

    #[must_use]
    pub fn batch_bytes(&self) -> u64 {
        (self.dead_tids.len() as u64 + self.redirects.len() as u64)
            .saturating_mul(SIFT_TID_BYTES)
            .saturating_add((self.dead_runs.len() as u64).saturating_mul(SIFT_RUN_BYTES))
    }

    #[must_use]
    pub fn runs_room(&self) -> i32 {
        vac_runs_room(
            self.dead_tids.len() as u64,
            self.redirects.len() as u64,
            self.dead_runs.len() as i32,
            self.budget,
            SIFT_TID_BYTES,
            SIFT_RUN_BYTES,
        )
    }

    #[must_use]
    pub fn is_full(&self) -> bool {
        self.batch_bytes() >= self.budget
    }

    #[must_use]
    pub fn has_pending(&self) -> bool {
        !self.dead_tids.is_empty() || !self.dead_runs.is_empty()
    }

    pub fn push_dead_runs(&mut self, runs: &[(u64, u64)], sb_lo: u32, sb_hi: u32) {
        self.dead_runs.extend_from_slice(runs);
        if sb_lo < self.sb_lo {
            self.sb_lo = sb_lo;
        }
        if sb_hi > self.sb_hi {
            self.sb_hi = sb_hi;
        }
    }

    pub fn prepare_drain(&mut self) -> (bool, u32, u32) {
        if !self.has_pending() {
            return (false, u32::MAX, 0);
        }
        self.dead_tids.sort_unstable();
        self.redirects.sort_unstable();
        self.dead_runs.sort_unstable_by_key(|r| r.0);
        (true, self.sb_lo, self.sb_hi)
    }

    pub fn finish_drain(&mut self, cleared: i64) {
        self.cleared += cleared;
        self.removed += self.dead_tids.len() as u64;
        self.batches += 1;
        self.dead_tids.clear();
        self.redirects.clear();
        self.dead_runs.clear();
        self.sb_lo = u32::MAX;
        self.sb_hi = 0;
    }

    #[must_use]
    pub fn dead_has(&self, key: u64) -> bool {
        if self.dead_tids.binary_search(&key).is_ok() {
            return true;
        }
        let idx = self.dead_runs.partition_point(|r| r.0 <= key);
        idx > 0 && key <= self.dead_runs[idx - 1].1
    }

    #[must_use]
    pub fn index_dead_has(&self, key: u64) -> bool {
        self.dead_has(key) && self.redirects.binary_search(&key).is_err()
    }

    pub fn sort_passed(&mut self) {
        self.passed.sort_unstable();
    }

    #[must_use]
    pub fn passed_has(&self, key: u64) -> bool {
        self.passed.binary_search(&key).is_ok()
    }

    /// Walks a HOT chain starting at `start_key`, returning `(all_dead, tail_key)`.
    pub fn chain_dead<O: F1VacOracle>(
        &self,
        oracle: &mut O,
        start_key: u64,
        mut record_passed: Option<&mut Vec<u64>>,
    ) -> (bool, u64) {
        let mut key = start_key;
        loop {
            let del = oracle.del_state(key);
            if !self.del_removable(&del) {
                return (false, key);
            }
            if !del.hot {
                return (true, key);
            }
            if let Some(out) = record_passed.as_deref_mut() {
                out.push(key);
            }
            key = del.succ;
        }
    }

    /// Evaluates one tombstone entry during `note_passed`.
    pub fn note_passed_entry<O: F1VacOracle>(&mut self, oracle: &mut O, e: &F1TombView) {
        if e.kind == SIFT_TOMB_UPDATE
            && (e.flags & SIFT_TOMB_HOT) != 0
            && oracle.xid_did_commit(e.xid)
            && xid_precedes(e.xid, self.oldest)
            && !oracle.hot_member(e.key)
        {
            let mut passed = core::mem::take(&mut self.passed);
            let _ = self.chain_dead(oracle, e.succ, Some(&mut passed));
            self.passed = passed;
        }
    }

    /// Evaluates `tomb_keep` on a tombstone entry.
    pub fn eval_tomb_keep<O: F1VacOracle>(
        &mut self,
        oracle: &mut O,
        e: &F1TombView,
    ) -> TombKeepAction {
        if oracle.xid_aborted(e.xid) {
            return TombKeepAction::Drop;
        }
        if e.kind == SIFT_TOMB_LOCK {
            if oracle.xid_in_progress(e.xid) || oracle.xid_is_current(e.xid) {
                self.note_xid(e.xid);
                return TombKeepAction::KeepUnchanged;
            }
            return TombKeepAction::Drop;
        }
        if oracle.xid_did_commit(e.xid) && xid_precedes(e.xid, self.oldest) {
            if e.kind != SIFT_TOMB_UPDATE || (e.flags & SIFT_TOMB_HOT) == 0 {
                return TombKeepAction::Drop;
            }
            let (is_dead, next) = if oracle.hot_member(e.key) {
                (self.passed_has(e.key), e.succ)
            } else {
                self.chain_dead(oracle, e.succ, None)
            };
            if is_dead {
                return TombKeepAction::Drop;
            }
            return TombKeepAction::KeepRewrite { new_succ: next };
        }
        self.note_xid(e.xid);
        TombKeepAction::KeepUnchanged
    }

    /// Evaluates one write-buffer row record during `vacuum_page`.
    pub fn eval_wbuf_record<O: F1VacOracle>(
        &mut self,
        oracle: &mut O,
        vblock: u32,
        off: u16,
        rec_flags: u16,
        rec_xmin: u32,
    ) -> WbufRecAction {
        if (rec_flags & SIFT_TBL_REC_DEAD) != 0 {
            return WbufRecAction::Unchanged;
        }
        let key = (u64::from(vblock) << 16) | u64::from(off);
        let mut dead = false;
        if xid_is_normal(rec_xmin) && oracle.xid_aborted(rec_xmin) {
            dead = true;
        } else {
            let del = oracle.del_state(key);
            if self.del_removable(&del) {
                dead = true;
                if del.hot && !self.chain_dead(oracle, del.succ, None).0 {
                    self.redirects.push(key);
                }
            } else if del.state == SIFT_TBL_DEL_DELETED || del.state == SIFT_TBL_DEL_UPDATED {
                self.dead += 1.0;
            } else if !xid_is_normal(rec_xmin) || !oracle.xid_in_progress(rec_xmin) {
                self.live += 1.0;
            }
        }
        if dead {
            self.dead_tids.push(key);
            return WbufRecAction::MarkDead;
        }
        if xid_is_normal(rec_xmin)
            && !oracle.xid_is_current(rec_xmin)
            && !oracle.xid_in_progress(rec_xmin)
            && xid_precedes(rec_xmin, self.oldest)
        {
            self.note_xid(FROZEN_XID);
            return WbufRecAction::FreezeXmin;
        }
        self.note_xid(rec_xmin);
        WbufRecAction::Unchanged
    }

    /// Evaluates one tombstone entry during `group_dead`.
    pub fn eval_group_dead_entry<O: F1VacOracle>(
        &mut self,
        oracle: &mut O,
        e: &F1TombView,
        wbuf_spans: &[(u64, u32)],
    ) {
        if e.kind == SIFT_TOMB_LOCK {
            return;
        }
        let vblock = e.key >> 16;
        if wbuf_spans
            .iter()
            .any(|&(vbase, vcap)| vblock >= vbase && vblock < vbase.saturating_add(u64::from(vcap)))
        {
            return;
        }
        if !oracle.xid_did_commit(e.xid) {
            return;
        }
        if !xid_precedes(e.xid, self.oldest) {
            self.dead += 1.0;
            self.group_dead += 1.0;
            return;
        }
        self.dead_tids.push(e.key);
        if e.kind == SIFT_TOMB_UPDATE
            && (e.flags & SIFT_TOMB_HOT) != 0
            && !self.chain_dead(oracle, e.succ, None).0
        {
            self.redirects.push(e.key);
        }
        let sb = (vblock / SIFT_SB_PAGES) as u32;
        if sb < self.sb_lo {
            self.sb_lo = sb;
        }
        if sb > self.sb_hi {
            self.sb_hi = sb;
        }
    }
}

/// Process-local Format 1 maintenance worker state (`vac_pg.c` globals).
#[derive(Copy, Clone, Debug)]
pub struct F1MaintRuntime {
    pub pass_max_active: i32,
    pub maintaining: bool,
    pub space_cap: u64,
    pub merge_cap: u64,
    pub merge_capped: bool,
    pub merge_bytes: u64,
    pub worker_tombs: u64,
    pub worker_scans: u64,
    pub pass_cleared: bool,
}

impl Default for F1MaintRuntime {
    fn default() -> Self {
        Self {
            pass_max_active: 0,
            maintaining: false,
            space_cap: u64::MAX,
            merge_cap: u64::MAX,
            merge_capped: false,
            merge_bytes: 0,
            worker_tombs: 0,
            worker_scans: 0,
            pass_cleared: false,
        }
    }
}

impl F1MaintRuntime {
    pub fn record_merge_finish(&mut self, bytes: u64, cap: u64) {
        self.merge_capped = bytes >= cap;
        self.merge_bytes = bytes;
    }

    #[must_use]
    pub fn pass_found_work(
        &self,
        promoted: i32,
        merged: i32,
        blocks_before: u32,
        blocks_after: u32,
    ) -> bool {
        pass_found_work(
            promoted,
            merged,
            self.merge_capped,
            blocks_before,
            blocks_after,
            self.pass_cleared,
        )
    }

    #[must_use]
    pub fn auto_defrag_decide(
        wm: &mut F1AutoDefragWatermark,
        input: &F1AutoDefragTickInput,
    ) -> bool {
        let out = eval_auto_defrag_tick(*wm, *input);
        *wm = out.watermark;
        out.request_maint
    }

    #[must_use]
    pub fn worker_initial_idle(&self, first_is_space: bool, found_work: bool) -> i32 {
        if first_is_space && !found_work {
            DEFRAG_IDLE_TRIES
        } else {
            0
        }
    }

    #[must_use]
    pub fn worker_next_idle(&self, found_work: bool, idle: i32) -> i32 {
        if found_work { 0 } else { idle + 1 }
    }
}

/// Rewrite (`VACUUM FULL` / `CLUSTER`) row-keep classifier & counters.
#[derive(Copy, Clone, Debug, Default)]
pub struct F1CopyCounter {
    pub oldest: u32,
    pub num_tuples: f64,
    pub tups_vacuumed: f64,
    pub tups_recently_dead: f64,
}

impl F1CopyCounter {
    #[must_use]
    pub fn new(oldest: u32) -> Self {
        Self {
            oldest,
            num_tuples: 0.0,
            tups_vacuumed: 0.0,
            tups_recently_dead: 0.0,
        }
    }

    pub fn classify<O: F1VacOracle>(
        &mut self,
        oracle: &mut O,
        key: u64,
        flags: u16,
        xmin: u32,
    ) -> bool {
        let xmin_norm = xid_is_normal(xmin);
        let xmin_ab = xmin_norm && oracle.xid_aborted(xmin);
        let mut del_state = SIFT_TBL_DEL_NONE;
        let mut del_prec = false;
        if (flags & SIFT_TBL_REC_DEAD) == 0 && !xmin_ab {
            let del = oracle.del_state(key);
            del_state = del.state;
            if del.state == SIFT_TBL_DEL_DELETED || del.state == SIFT_TBL_DEL_UPDATED {
                del_prec = xid_precedes(del.xid, self.oldest);
            }
        }
        match classify_copy_row(flags, xmin_norm, xmin_ab, del_state, del_prec) {
            F1CopyKeepAction::Vacuumed => {
                self.tups_vacuumed += 1.0;
                false
            }
            F1CopyKeepAction::RecentlyDead => {
                self.tups_recently_dead += 1.0;
                false
            }
            F1CopyKeepAction::Keep => {
                self.num_tuples += 1.0;
                true
            }
        }
    }
}

/// Sorted TID set for `sift_tbl_index_validate_scan` (`TidList have`).
#[derive(Clone, Debug, Default)]
pub struct F1ValidateTidSet {
    pub addrs: Vec<u64>,
    pub pos: usize,
    pub max: usize,
}

impl F1ValidateTidSet {
    #[must_use]
    pub fn new(max: usize) -> Self {
        Self {
            addrs: Vec::new(),
            pos: 0,
            max,
        }
    }

    pub fn push(&mut self, addr: u64) -> bool {
        if self.addrs.len() >= self.max {
            return false;
        }
        self.addrs.push(addr);
        true
    }

    #[must_use]
    pub fn is_full(&self) -> bool {
        self.addrs.len() >= self.max
    }

    #[must_use]
    pub fn contains(&self, addr: u64) -> bool {
        self.addrs.binary_search(&addr).is_ok()
    }

    pub fn next_addr(&mut self) -> Option<u64> {
        if self.pos < self.addrs.len() {
            let v = self.addrs[self.pos];
            self.pos += 1;
            Some(v)
        } else {
            None
        }
    }
}

pub use sift_abi::xid::{xid_is_normal, xid_precedes};
