//! Backend-local maintenance step accounting, budget FSM, worker stay-loop policy,
//! blocker/unconnected classification, and F1 segment-switch planner
//! (extracted from `src/core/maint/{sched_pg,maint}.c`).

use std::collections::HashSet;

use crate::step_policy::{kind_backoff_ms, pg_sqlstate};
use crate::types::{SkipReason, StepOutcome, UnconnectedReason};

/// `SIFT_STEP_IDLE / DONE / FAILED / BUSY` (`src/core/maint/maint.h`).
pub const STEP_RES_IDLE: u32 = 0;
pub const STEP_RES_DONE: u32 = 1;
pub const STEP_RES_FAILED: u32 = 2;
pub const STEP_RES_BUSY: u32 = 3;

/// `SIFT_META_FAILURES_MASK` (`src/core/f1/page.h`).
pub const META_FAILURES_MASK: u32 = 0xFF;

/// `SIFT_SEG_IMMUTABLE` (`src/core/f1/page.h`).
pub const SEG_IMMUTABLE: u8 = 1;
/// `SIFT_SEG_WBUF_SEALED` (`src/core/f1/page.h`).
pub const SEG_WBUF_SEALED: u8 = 3;
/// `SIFT_SEG_SCOPE` (`src/core/f1/page.h`).
pub const SEG_SCOPE_FLAG: u16 = 0x0008;
/// `SIFT_DIR_WIDE_MAX` (`src/core/f1/page.h`).
pub const DIR_WIDE_MAX: usize = 32_768;

/// Per-backend step accounting and byte-budget state machine
/// (replaces static step variables and budget checks in `src/core/maint/sched_pg.c`).
#[derive(Clone, Debug, Default)]
pub struct StepAccountant {
    pub stepping: bool,
    pub accounting: bool,
    pub cut: bool,
    pub write_deferred: bool,
    pub oversize_admitted: bool,
    pub budget_exhausted: bool,
    pub skip: u32,
    pub unsettled_horizon: u64,
    pub phase: u32,
    pub done: u64,
    pub total: u64,
    pub written: u64,
    pub objects: u64,
    pub wal_at: u64,
    pub started_at: i64,
    pub aux_workers: i32,
    pub peak_aux_workers: i32,
    pub last_yielded: bool,
}

impl StepAccountant {
    pub const fn new() -> Self {
        Self {
            stepping: false,
            accounting: false,
            cut: false,
            write_deferred: false,
            oversize_admitted: false,
            budget_exhausted: false,
            skip: 0,
            unsettled_horizon: 0,
            phase: 0,
            done: 0,
            total: 0,
            written: 0,
            objects: 0,
            wal_at: 0,
            started_at: 0,
            aux_workers: 0,
            peak_aux_workers: 0,
            last_yielded: false,
        }
    }

    /// Starts accounting for a maintenance step (`sift_maint_step_begin`).
    pub fn begin(&mut self, wal_bytes: u64) -> bool {
        if self.accounting {
            return false;
        }
        self.accounting = true;
        self.cut = false;
        self.write_deferred = false;
        self.oversize_admitted = false;
        self.budget_exhausted = false;
        self.wal_at = wal_bytes;
        self.written = 0;
        self.objects = 0;
        self.aux_workers = 0;
        self.peak_aux_workers = 0;
        true
    }

    /// Ends accounting for a maintenance step (`sift_maint_step_end`).
    /// Returns `(was_accounting, peak_aux_workers)`.
    pub fn end(&mut self) -> (bool, i32) {
        let was = self.accounting;
        let peak = self.peak_aux_workers;
        self.accounting = false;
        (was, peak)
    }

    /// Marks the start of a paced scheduler step (`paced_step`).
    pub fn start_paced(&mut self, started_at: i64) {
        self.started_at = started_at;
        self.skip = SkipReason::None as u32;
        self.unsettled_horizon = 0;
        self.last_yielded = false;
        self.stepping = true;
    }

    /// Marks the end of a paced scheduler step; returns `(was_stepping, started_at, written, wal_at)`.
    pub fn stop_paced(&mut self) -> (bool, i64, u64, u64) {
        let out = (self.stepping, self.started_at, self.written, self.wal_at);
        self.stepping = false;
        out
    }

    /// Updates `(phase, done, total)` when `stepping`; returns whether `stepping` is active.
    pub fn set_stage(&mut self, phase: u32, done: u64, total: u64) -> bool {
        if !self.stepping {
            return false;
        }
        self.phase = phase;
        self.done = done;
        self.total = total;
        true
    }

    /// Updates `phase` when `stepping`; returns whether `stepping` is active.
    pub fn set_phase(&mut self, phase: u32) -> bool {
        if !self.stepping {
            return false;
        }
        self.phase = phase;
        true
    }

    pub fn note_written(&mut self, bytes: u64) {
        if self.accounting {
            self.written = self.written.wrapping_add(bytes);
        }
    }

    pub fn note_cut(&mut self) {
        self.cut = self.accounting;
    }

    pub fn note_objects(&mut self, bytes: u64) -> bool {
        if !self.stepping {
            return false;
        }
        self.objects = self.objects.wrapping_add(bytes);
        true
    }

    /// Adjusts `aux_workers` when `accounting`; returns `true` if a progress update should be emitted.
    pub fn note_aux_workers(&mut self, change: i32) -> bool {
        if !self.accounting || change == 0 {
            return false;
        }
        self.aux_workers = self.aux_workers.saturating_add(change).max(0);
        if self.aux_workers > self.peak_aux_workers {
            self.peak_aux_workers = self.aux_workers;
        }
        self.stepping
    }

    #[inline]
    pub const fn progressed(&self) -> bool {
        self.written > 0 || self.cut || self.done > 0
    }

    #[inline]
    pub const fn step_bytes(&self, cur_wal: u64) -> u64 {
        self.written.wrapping_add(cur_wal.wrapping_sub(self.wal_at))
    }

    #[inline]
    pub const fn wal_delta(&self, cur_wal: u64) -> u64 {
        cur_wal.saturating_sub(self.wal_at)
    }

    /// Evaluates whether the byte budget alone is exhausted (`sift_maint_step_spent` fast check).
    pub fn budget_spent(&mut self, budget: u64, cur_wal: u64) -> bool {
        if !self.accounting {
            return false;
        }
        if self.write_deferred || self.step_bytes(cur_wal) >= budget {
            self.budget_exhausted = true;
            return true;
        }
        false
    }

    /// Evaluates whether the step's byte budget or yield condition is exhausted
    /// (`sift_maint_step_spent`).
    pub fn is_spent(
        &mut self,
        budget: u64,
        cur_wal: u64,
        lock_waiter: bool,
        cap_yield: bool,
        worker_should_yield: bool,
    ) -> bool {
        if !self.accounting {
            return false;
        }
        if self.budget_spent(budget, cur_wal) {
            return true;
        }
        lock_waiter || cap_yield || (self.progressed() && worker_should_yield)
    }

    /// Evaluates whether a write of `bytes` is permitted under `budget` (`step_can_write`).
    pub fn can_write(
        &mut self,
        budget: u64,
        bytes: u64,
        indivisible: bool,
        started: u64,
        cur_wal: u64,
        commit: bool,
    ) -> bool {
        if !self.accounting {
            return true;
        }
        let spent = self.step_bytes(cur_wal);
        if self.write_deferred || self.oversize_admitted || spent >= budget {
            self.budget_exhausted = true;
            return false;
        }
        if bytes <= budget - spent {
            return true;
        }
        if indivisible && !self.oversize_admitted && started == 0 {
            if commit {
                self.oversize_admitted = true;
            }
            return true;
        }
        self.write_deferred = true;
        self.budget_exhausted = true;
        false
    }

    pub fn note_skip(&mut self, why: u32, horizon: u64) {
        self.skip = why;
        self.unsettled_horizon = horizon;
    }

    /// Derives the final `SkipReason` code for a finished step (`skip_of`).
    pub const fn skip_of(&self, outcome: u32) -> u32 {
        if self.skip != SkipReason::None as u32 {
            return self.skip;
        }
        if self.budget_exhausted
            && (outcome == StepOutcome::More as u32 || outcome == StepOutcome::Deferred as u32)
        {
            return SkipReason::BudgetExhausted as u32;
        }
        if outcome == StepOutcome::Busy as u32 {
            SkipReason::LockBusy as u32
        } else if outcome == StepOutcome::Failed as u32 {
            SkipReason::Error as u32
        } else {
            SkipReason::None as u32
        }
    }

    /// Normalizes the raw step outcome after yield and transient-skip checks (`paced_step`).
    pub fn finalize_outcome(
        &mut self,
        raw_outcome: u32,
        lock_yielded: bool,
        cap_yielded: bool,
    ) -> u32 {
        self.last_yielded = lock_yielded || cap_yielded;
        let mut r = raw_outcome;
        if lock_yielded && (r == StepOutcome::More as u32 || r == StepOutcome::Deferred as u32) {
            r = StepOutcome::Busy as u32;
        }
        if r == StepOutcome::Failed as u32 && skip_is_transient(self.skip) {
            r = if self.skip == SkipReason::LockBusy as u32 {
                StepOutcome::Busy as u32
            } else {
                StepOutcome::Deferred as u32
            };
        }
        r
    }

    /// Consumes `last_yielded` for `host_pace`.
    pub fn take_last_yielded(&mut self) -> bool {
        let v = self.last_yielded;
        self.last_yielded = false;
        v
    }
}

/// Mirrors `sift_maint_skip_is_transient` in `src/core/maint/sched.h`.
pub const fn skip_is_transient(why: u32) -> bool {
    matches!(
        why,
        1 /* LOCK_BUSY */
        | 2 /* PACER_OLTP */
        | 3 /* UNSETTLED_DV */
        | 7 /* PREPARED_XACT */
        | 8 /* STANDBY_STREAM */
        | 9 /* STANDBY_LAG */
        | 10 /* STORAGE_BACKPRESSURE */
        | 11 /* INSUFFICIENT_RELOC_SPACE */
        | 12 /* SNAPSHOT_HELD */
        | 13 /* DEP_QUARANTINED */
        | 14 /* UNSUPPORTED_CAP */
        | 15 /* CAP_REACHED */
        | 16 /* PAUSED */
        | 17 /* BUDGET_EXHAUSTED */
    )
}

/// Estimates write cost in bytes for `pages` (`sift_maint_page_write_cost`).
#[inline]
pub const fn page_write_cost(pages: u64, needs_wal: bool, blcksz: u64, xlog_image: u64) -> u64 {
    pages.saturating_mul(blcksz + if needs_wal { xlog_image } else { 0 })
}

/// Classifies why a background maintenance worker exited before connecting (`unconnected_why`).
pub const fn classify_unconnected(
    terminated: bool,
    db_valid: bool,
    connect_sqlstate: i32,
) -> UnconnectedReason {
    const UNDEFINED_DATABASE: i32 = pg_sqlstate(b"3D000");
    const OBJECT_NOT_IN_PREREQ: i32 = pg_sqlstate(b"55000");
    if terminated {
        return UnconnectedReason::Terminated;
    }
    if !db_valid
        && (connect_sqlstate == UNDEFINED_DATABASE || connect_sqlstate == OBJECT_NOT_IN_PREREQ)
    {
        return UnconnectedReason::DbGone;
    }
    UnconnectedReason::Failed
}

/// Returns the static blocker reason slug (`sift_maint_blocker_reason`).
#[allow(clippy::too_many_arguments)]
pub const fn maint_blocker_slug(
    max_workers: i32,
    has_table: bool,
    launcher_registered: bool,
    launcher_val: u32,
    launcher_async: u32,
    reset_async_off: bool,
    effective_max: i32,
) -> Option<&'static str> {
    if max_workers == 0 {
        return Some("workers_disabled");
    }
    if !has_table || (launcher_registered && launcher_val == 0) {
        return Some("launcher_unavailable");
    }
    let async_off = if launcher_registered {
        launcher_async == 0
    } else {
        reset_async_off
    };
    if async_off {
        return Some("async_disabled");
    }
    if effective_max <= 0 {
        return Some("worker_capacity");
    }
    None
}

/// Computes F1 retry timestamp in microseconds (`sift_maint_f1_retry_at`).
#[inline]
pub const fn f1_retry_at_us(
    maint_requested_at: i64,
    meta_flags: u32,
    naptime_ms: i64,
    p0_drain: bool,
    backoff_limit_ms: i64,
) -> i64 {
    let ms = kind_backoff_ms(
        meta_flags & META_FAILURES_MASK,
        naptime_ms,
        p0_drain,
        backoff_limit_ms,
    );
    maint_requested_at.saturating_add(ms.saturating_mul(1_000))
}

/// Returns whether F1 maintenance is currently within failure backoff (`sift_maint_in_kind_backoff`).
#[inline]
pub const fn f1_in_kind_backoff(
    now_us: i64,
    maint_requested_at: i64,
    meta_flags: u32,
    naptime_ms: i64,
    p0_drain: bool,
    backoff_limit_ms: i64,
) -> bool {
    (meta_flags & META_FAILURES_MASK) != 0
        && now_us
            < f1_retry_at_us(
                maint_requested_at,
                meta_flags,
                naptime_ms,
                p0_drain,
                backoff_limit_ms,
            )
}

/// Evaluates whether `sift_maint_request_worker` should start a worker or schedule a retry.
/// Returns `(should_start, retry_at_us)` (`retry_at_us == 0` if no retry should be scheduled).
#[allow(clippy::too_many_arguments)]
pub const fn eval_request_worker(
    now_us: i64,
    maint_requested_at: i64,
    meta_flags: u32,
    naptime_ms: i64,
    stays: bool,
    p0: bool,
    backoff_limit_ms: i64,
    index_out: bool,
) -> (bool, i64) {
    let backed_off = if stays || p0 {
        f1_in_kind_backoff(
            now_us,
            maint_requested_at,
            meta_flags,
            naptime_ms,
            p0,
            backoff_limit_ms,
        )
    } else {
        let ms = kind_backoff_ms(
            meta_flags & META_FAILURES_MASK,
            naptime_ms,
            false,
            backoff_limit_ms,
        );
        now_us.saturating_sub(maint_requested_at) < ms.saturating_mul(1_000)
    };
    let retry_at = if backed_off && (meta_flags & META_FAILURES_MASK) != 0 && !index_out {
        f1_retry_at_us(
            maint_requested_at,
            meta_flags,
            naptime_ms,
            p0,
            backoff_limit_ms,
        )
    } else {
        0
    };
    (!backed_off && !index_out, retry_at)
}

/// Stateful loop policy for `sift_maint_worker_stay`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct StayLoopPolicy {
    pub look_ms: i64,
    pub idle: i32,
}

impl Default for StayLoopPolicy {
    fn default() -> Self {
        Self::new()
    }
}

impl StayLoopPolicy {
    pub const fn new() -> Self {
        Self {
            look_ms: 100,
            idle: 0,
        }
    }

    /// Evaluates one stay-loop round. Returns `Some(nap_ms)` to keep staying, or `None` to exit.
    pub fn next_nap(
        &mut self,
        worked: bool,
        last_res: u32,
        left_ms: i64,
        yielded: bool,
    ) -> Option<i64> {
        self.idle = if worked || last_res == STEP_RES_BUSY {
            0
        } else {
            self.idle + 1
        };
        if last_res == STEP_RES_FAILED || left_ms <= 0 || self.idle >= 2 || yielded {
            return None;
        }
        let nap = left_ms.min(self.look_ms);
        self.look_ms = (self.look_ms.saturating_mul(2)).min(1000);
        Some(nap)
    }
}

/// Result of in-place F1 directory segment replacement (`sift_maint_switch_segments`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SegmentSwitchOutcome {
    pub new_len: usize,
    pub insert_at: usize,
    pub sub_ndocs: u64,
    pub add_ndocs: u64,
    pub sub_sum_dl: u64,
    pub add_sum_dl: u64,
    pub overflow: bool,
}

/// Trait abstracting the fields `switch_segments_in_place` inspects on a segment entry.
pub trait SegEntryMeta: Copy {
    fn seg_gen(&self) -> u64;
    fn seg_kind(&self) -> u8;
    fn seg_flags(&self) -> u16;
    fn seg_ndocs(&self) -> u64;
    fn seg_sum_dl(&self) -> u64;
}

/// Replaces segments whose generation is in `old_gens` with `new_segs`, returning
/// `(result_segments, outcome)` (or `outcome.overflow == true` without inserting `new_segs`
/// when `kept + new_segs.len() > max_segs`).
pub fn switch_segments<T: SegEntryMeta>(
    cur: &[T],
    old_gens: &[u64],
    new_segs: &[T],
    max_segs: usize,
) -> (Vec<T>, SegmentSwitchOutcome) {
    let old_set: HashSet<u64> = old_gens.iter().copied().collect();
    let mut kept = Vec::with_capacity(cur.len().saturating_add(new_segs.len()));
    let mut at: Option<usize> = None;
    let mut sub_ndocs = 0u64;
    let mut sub_sum_dl = 0u64;

    for &e in cur {
        let replaced = old_set.contains(&e.seg_gen());
        if replaced && at.is_none() {
            at = Some(kept.len());
        }
        if replaced && e.seg_kind() == SEG_IMMUTABLE && (e.seg_flags() & SEG_SCOPE_FLAG) == 0 {
            sub_ndocs = sub_ndocs.wrapping_add(e.seg_ndocs());
            sub_sum_dl = sub_sum_dl.wrapping_add(e.seg_sum_dl());
        }
        if !replaced {
            kept.push(e);
        }
    }

    let k = new_segs.len();
    let n = kept.len();
    if k > 0 {
        let insert_at = at.unwrap_or(n);
        if n + k > max_segs {
            return (
                kept,
                SegmentSwitchOutcome {
                    new_len: n,
                    insert_at,
                    sub_ndocs,
                    add_ndocs: 0,
                    sub_sum_dl,
                    add_sum_dl: 0,
                    overflow: true,
                },
            );
        }
        let mut add_ndocs = 0u64;
        let mut add_sum_dl = 0u64;
        for &e in new_segs {
            if e.seg_kind() == SEG_IMMUTABLE && (e.seg_flags() & SEG_SCOPE_FLAG) == 0 {
                add_ndocs = add_ndocs.wrapping_add(e.seg_ndocs());
                add_sum_dl = add_sum_dl.wrapping_add(e.seg_sum_dl());
            }
        }
        let mut out = Vec::with_capacity(n + k);
        out.extend_from_slice(&kept[..insert_at]);
        out.extend_from_slice(new_segs);
        out.extend_from_slice(&kept[insert_at..]);
        return (
            out,
            SegmentSwitchOutcome {
                new_len: n + k,
                insert_at,
                sub_ndocs,
                add_ndocs,
                sub_sum_dl,
                add_sum_dl,
                overflow: false,
            },
        );
    }

    (
        kept,
        SegmentSwitchOutcome {
            new_len: n,
            insert_at: at.unwrap_or(0),
            sub_ndocs,
            add_ndocs: 0,
            sub_sum_dl,
            add_sum_dl: 0,
            overflow: false,
        },
    )
}

impl SegEntryMeta for sift_abi::engine::CSiftSegEntry {
    #[inline]
    fn seg_gen(&self) -> u64 {
        self.generation
    }
    #[inline]
    fn seg_kind(&self) -> u8 {
        self.kind
    }
    #[inline]
    fn seg_flags(&self) -> u16 {
        self.flags
    }
    #[inline]
    fn seg_ndocs(&self) -> u64 {
        self.ndocs
    }
    #[inline]
    fn seg_sum_dl(&self) -> u64 {
        self.sum_dl
    }
}
