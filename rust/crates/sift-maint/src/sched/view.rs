//! What the views show of the queue: its rows, the state of a relation, and the errors of its jobs.

use super::request::{CMaintRow, CMaintStatus, OUTCOMES, TIER_P1, TIER_P3, aged_score};
use super::state::MaintState;
use crate::maint_shm_consts::{SIFT_PHASE_TRUNCATE, SIFT_SKIP_DEBOUNCE, SIFT_SKIP_N, SIFT_SKIP_PEER};
use crate::pick_alg::{CAdmission, defer_starved};
use crate::sched_abi_types::CMaintLive;
use crate::shm_defer::{
    CMaintJobErr, CMaintRelState, SIFT_MAINT_ERR_DETAIL_LEN, SIFT_MAINT_JOB_ERRS, SIFT_MK_TAIL_SHRINK,
};
use crate::types::MAINT_SLOTS;
use core::ffi::CStr;
use sift_host::pg_consts::{SIFT_SKIP_ERROR, SIFT_SKIP_NONE, SIFT_SKIP_PACER_OLTP, SIFT_SKIP_STANDBY_STREAM};

/// Why a delayed slot waits, by the outcome of its last step.
const WAITS_AFTER: [u32; OUTCOMES] = [
    SIFT_SKIP_DEBOUNCE,
    SIFT_SKIP_DEBOUNCE,
    SIFT_SKIP_PEER,
    SIFT_SKIP_PACER_OLTP,
    SIFT_SKIP_ERROR,
    SIFT_SKIP_DEBOUNCE,
    SIFT_SKIP_ERROR,
];

const SKIP_NAMES: [&CStr; SIFT_SKIP_N as usize] = [
    c"none",
    c"lock_busy",
    c"pacer_oltp",
    c"unsettled_dv",
    c"error",
    c"db_connect_backoff",
    c"quarantined",
    c"prepared_xact",
    c"standby_stream",
    c"standby_lag",
    c"storage_backpressure",
    c"insufficient_reloc_space",
    c"snapshot_held",
    c"dep_quarantined",
    c"unsupported_cap",
    c"cap_reached",
    c"paused",
    c"budget_exhausted",
    c"already_clean",
    c"debounce",
    c"peer",
];
const OUTCOME_NAMES: [&CStr; OUTCOMES] = [c"done", c"more", c"busy", c"deferred", c"failed", c"gone", c"reaped"];

pub fn skip_name(why: u32) -> &'static CStr {
    SKIP_NAMES.get(why as usize).copied().unwrap_or(c"unknown")
}

pub fn outcome_name(outcome: u32) -> &'static CStr {
    OUTCOME_NAMES.get(outcome as usize).copied().unwrap_or(c"unknown")
}

impl CMaintJobErr {
    fn is_of(&self, db: u32, rel: u32) -> bool {
        self.sqlstate != 0 && self.db == db && self.rel == rel
    }
}

impl MaintState {
    pub fn status(&self, coalesced: u64) -> CMaintStatus {
        let mut stats = self.stats;
        stats.coalesced = stats.coalesced.wrapping_add(coalesced);
        CMaintStatus {
            workers_active: self.active_workers,
            workers_max: self.max_workers,
            queued: self.queued_tier,
            claimed: self.nclaimed,
            _pad: 0,
            stats,
        }
    }

    pub(super) fn rows(&self, now: i64, max_derived: i32) -> Vec<CMaintRow> {
        let admission = self.admission(now, max_derived);
        let standby = self.recent.iter().filter(|r| r.skip == SIFT_SKIP_STANDBY_STREAM).map(|r| CMaintRow {
            db: r.db,
            rel: r.rel,
            kind: r.kind,
            tier: TIER_P3,
            phase: u32::from(SIFT_PHASE_TRUNCATE),
            started_at: r.at,
            last_skip: r.skip,
            ..CMaintRow::default()
        });
        let queued = self.queued().iter().map(|&i| self.queued_row(&admission, usize::from(i)));
        let claimed = self.claimed().iter().map(|&i| self.claimed_row(usize::from(i)));
        queued.chain(claimed).chain(standby).take(MAINT_SLOTS).collect()
    }

    fn row(&self, i: usize) -> CMaintRow {
        let s = &self.slot[i];
        CMaintRow {
            pid: s.pid,
            db: s.db,
            rel: s.rel,
            part_id: s.part_id,
            kind: s.kind(),
            tier: s.tier(),
            priority: s.score,
            phase: u32::from(s.phase),
            done: s.done,
            total: s.total,
            bytes_written: s.bytes_written,
            last_skip: u32::from(s.last_skip),
            last_sqlstate: s.last_sqlstate,
            first_due: self.first_due[i],
            tally: self.tally[i],
            ..CMaintRow::default()
        }
    }

    fn queued_row(&self, a: &CAdmission, i: usize) -> CMaintRow {
        let s = &self.slot[i];
        let why = self.admission_blocker(a, i);
        let waits = why == SIFT_SKIP_DEBOUNCE;
        let mut row = self.row(i);
        row.queued = true;
        row.total = if row.total > 0 { row.total.max(row.done) } else { 0 };
        row.priority = aged_score(s.score, s.tier(), s.enqueued_at, a.now);
        row.started_at = s.enqueued_at;
        row.not_before = s.not_before;
        row.blocked_until = if waits { s.not_before } else { 0 };
        row.blocker = match (waits, u32::from(s.last_skip)) {
            (false, _) => why,
            (true, SIFT_SKIP_NONE) => WAITS_AFTER[usize::from(self.tally[i].last)],
            (true, skip) => skip,
        };
        row
    }

    fn claimed_row(&self, i: usize) -> CMaintRow {
        let s = &self.slot[i];
        let live: CMaintLive = self.live[usize::from(s.active_pos)];
        let mut row = self.row(i);
        row.live = live;
        row.started_at = s.claimed_at;
        row.done = s.done.saturating_add(live.done);
        row.bytes_written = s.bytes_written.saturating_add(live.bytes_written);
        if live.total > 0 {
            row.total = s.total.max(s.done.saturating_add(live.total));
        }
        if row.total > 0 {
            row.total = row.total.max(row.done);
        }
        row
    }

    pub(super) fn forget_job_errs(&mut self, db: u32, rel: u32, kind: u32) {
        for e in self.job_errs.iter_mut().filter(|e| e.is_of(db, rel) && u32::from(e.kind) == kind) {
            *e = CMaintJobErr::default();
        }
    }

    pub fn note_job_err(&mut self, db: u32, rel: u32, kind: u32, sqlstate: u32, detail: &[u8]) {
        if sqlstate == 0 {
            return;
        }
        let known = self.job_errs.iter().position(|e| e.is_of(db, rel) && u32::from(e.kind) == kind);
        let at = known.unwrap_or_else(|| {
            let free = self.job_errs.iter().position(|e| e.sqlstate == 0);
            let at = free.unwrap_or(self.job_errs_next as usize % SIFT_MAINT_JOB_ERRS);
            self.job_errs_next = self.job_errs_next.wrapping_add(u32::from(free.is_none()));
            self.job_errs[at] = CMaintJobErr { db, rel, kind: kind as u8, ..CMaintJobErr::default() };
            at
        });
        let e = &mut self.job_errs[at];
        e.sqlstate = sqlstate;
        if e.detail[0] == 0 {
            let n = detail.len().min(SIFT_MAINT_ERR_DETAIL_LEN - 1);
            e.detail[..n].copy_from_slice(&detail[..n]);
        }
    }

    /// Forgets the errors of a kind of job of a relation, also in its slot in the queue.
    pub fn clear_job_err(&mut self, db: u32, rel: u32, kind: u32) {
        self.forget_job_errs(db, rel, kind);
        let queued: Vec<usize> = self.of_rel(db, rel).filter(|&i| self.slot[i].kind() == kind).collect();
        for i in queued {
            let s = &mut self.slot[i];
            s.last_sqlstate = 0;
            if u32::from(s.last_skip) == SIFT_SKIP_ERROR {
                s.last_skip = SIFT_SKIP_NONE as u8;
            }
        }
    }

    pub fn rel_state(&self, db: u32, rel: u32) -> CMaintRelState {
        let mut st = CMaintRelState { running: self.rel_claimed(db, rel), ..CMaintRelState::default() };
        let (mut last, mut sqlstate) = (0, 0);
        for s in self.of_rel(db, rel).map(|i| &self.slot[i]) {
            if s.not_before > 0 && (st.next_retry == 0 || s.not_before < st.next_retry) {
                st.next_retry = s.not_before;
            }
            if s.last_sqlstate != 0 {
                sqlstate = s.last_sqlstate;
            }
            if u32::from(s.last_skip) != SIFT_SKIP_NONE && s.enqueued_at >= last {
                last = s.enqueued_at;
                st.last_skip = u32::from(s.last_skip);
                st.last_sqlstate = s.last_sqlstate;
            }
        }
        let shrunk = self.recent_of(db, rel, SIFT_MK_TAIL_SHRINK);
        if shrunk.is_of(db, rel, SIFT_MK_TAIL_SHRINK) && shrunk.at >= last && shrunk.skip != SIFT_SKIP_NONE {
            st.last_skip = shrunk.skip;
        }
        let noted = self.job_errs.iter().find(|e| e.is_of(db, rel));
        if let Some(e) = noted {
            st.err_detail = e.detail;
        }
        let known = [st.last_sqlstate, sqlstate, noted.map_or(0, |e| e.sqlstate)];
        st.last_sqlstate = known.into_iter().find(|&code| code != 0).unwrap_or(0);
        st
    }

    /// When the next delayed job of a relation runs.
    pub fn next_run(&self, db: u32, rel: u32) -> Option<i64> {
        self.of_rel(db, rel).map(|i| self.slot[i].not_before).filter(|&at| at > 0).min()
    }
}

/// Marks the cold rows that wait because their database is busy, and puts the rows in the order of the views.
pub(super) fn arrange(rows: &mut [CMaintRow], now: i64, defers: impl Fn(u32) -> bool) {
    let (mut db, mut waits) = (0, false);
    for r in rows.iter_mut() {
        if !r.queued || r.blocker != SIFT_SKIP_NONE || r.tier <= TIER_P1 || defer_starved(r.first_due, now) {
            continue;
        }
        if r.db != db {
            db = r.db;
            waits = defers(db);
        }
        if waits {
            r.blocker = SIFT_SKIP_PACER_OLTP;
        }
    }
    let place = |r: &CMaintRow| (r.queued, core::cmp::Reverse(r.priority), r.rel);
    sift_host::sort::sort_by(rows, &mut |a, b| place(a).cmp(&place(b)));
}
