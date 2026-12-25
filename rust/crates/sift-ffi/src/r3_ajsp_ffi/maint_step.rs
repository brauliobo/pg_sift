//! Live C-ABI cutover for `src/core/maint/{step,sched_vacuum,drain,rescan_start,sched_worker_build}.c`.

use crate::maint_pg_ffi::sched::sift_maint_begin;
use crate::maint_pg_ffi::sched::sift_maint_end;
use core::cell::RefCell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_maint::r3_core::{
    BackendRelHold, BackendRelHoldTable, DrainHoldStack, REL_HELD_MAX, StepLockWatch,
    classify_pg_step_error, kind_backoff_ms, step_uses_row_exclusive_lock,
};
use sift_maint::step_acct::{
    META_FAILURES_MASK, SegEntryMeta, StayLoopPolicy, StepAccountant, classify_unconnected,
    eval_request_worker, f1_in_kind_backoff, f1_retry_at_us, maint_blocker_slug, page_write_cost,
    switch_segments,
};

use crate::guard::opt_slice;
use crate::r3_f1_ct_ffi::CSiftSegEntry;
use crate::tbc_rest_ffi::maint_types::{SIFT_MAINT_DEFER_STARVE_US, SIFT_TIER_P2};

thread_local! {
    static STEP_WATCH: RefCell<StepLockWatch> = const { RefCell::new(StepLockWatch::new()) };
    static STEP_ACCT: RefCell<StepAccountant> = const { RefCell::new(StepAccountant::new()) };
    static REL_HOLDS: RefCell<BackendRelHoldTable> = const { RefCell::new(BackendRelHoldTable::new()) };
    static DRAIN_STACK: RefCell<DrainHoldStack> = const { RefCell::new(DrainHoldStack::new()) };
}

impl SegEntryMeta for CSiftSegEntry {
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

/// Resets per-step lock watch state (`sift_maint_step_lock_reset`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_step_lock_reset() {
    STEP_WATCH.with(|w| w.borrow_mut().reset());
}

/// Returns whether the current cold step was admitted (`sift_maint_step_cold_admitted`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_step_cold_admitted() -> bool {
    STEP_WATCH.with(|w| w.borrow().cold_admitted)
}

/// Sets `step_cold_admitted` from C step runner.
pub(crate) fn sift_rs_maint_step_set_cold_admitted(val: bool) {
    STEP_WATCH.with(|w| w.borrow_mut().cold_admitted = val);
}

/// Returns whether the current step yielded on lock contention (`sift_maint_step_lock_yielded`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_step_lock_yielded() -> bool {
    STEP_WATCH.with(|w| w.borrow().lock_yielded)
}

/// Sets `step_lock_yielded`.
pub(crate) fn sift_rs_maint_step_set_lock_yielded(val: bool) {
    STEP_WATCH.with(|w| w.borrow_mut().lock_yielded = val);
}

/// Returns whether the current step yielded on P0 cap (`sift_maint_step_cap_yielded`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_step_cap_yielded() -> bool {
    STEP_WATCH.with(|w| w.borrow().cap_yielded)
}

/// Sets `step_cap_yielded`.
pub(crate) fn sift_rs_maint_step_set_cap_yielded(val: bool) {
    STEP_WATCH.with(|w| w.borrow_mut().cap_yielded = val);
}

/// Adds `relid` to the current step's watched lock list.
pub(crate) fn sift_rs_maint_step_watch_add(relid: u32) {
    STEP_WATCH.with(|w| w.borrow_mut().watch(relid));
}

/// Copies watched relation OIDs into `out[0..3]` and returns the count.
///
/// # Safety
/// `out` must point to at least 3 writable `u32` slots.
pub(crate) unsafe fn sift_rs_maint_step_watch_list(out: *mut u32) -> c_int {
    STEP_WATCH.with(|w| {
        let w = w.borrow();
        for i in 0..w.nrels {
            // SAFETY: `i < 3` and `out` has capacity 3.
            unsafe { *out.add(i) = w.rels[i] };
        }
        w.nrels as c_int
    })
}

/// Returns whether `claim` is a cold P2/P3 claim still subject to pacer gating.
pub(crate) fn sift_rs_maint_step_cold_paced(tier: u32, first_due: i64, now: i64) -> bool {
    tier >= SIFT_TIER_P2 && (now - first_due) < SIFT_MAINT_DEFER_STARVE_US
}

/// Returns `true` if the step uses `RowExclusiveLock`, `false` for `ShareUpdateExclusiveLock`.
pub(crate) fn sift_rs_maint_step_uses_row_excl(kind: u32, part_id: u64) -> bool {
    step_uses_row_exclusive_lock(kind, part_id)
}

/// Classifies a PostgreSQL error code + optional message for maintenance step error handling.
///
/// # Safety
/// `message` may be null or a valid NUL-terminated C string; out pointers may be null.
pub(crate) unsafe fn sift_rs_maint_classify_pg_error(
    sqlerrcode: c_int,
    message: *const c_char,
    skip_out: *mut u32,
    step_out: *mut u32,
) -> bool {
    let (has_quar, has_reloc) = if message.is_null() {
        (false, false)
    } else {
        // SAFETY: caller provides a valid NUL-terminated C string.
        let s = unsafe { CStr::from_ptr(message) }.to_string_lossy();
        (s.contains("quarantined"), s.contains("relocation"))
    };
    let (skip, step, transient) = classify_pg_step_error(sqlerrcode, has_quar, has_reloc);
    if !skip_out.is_null() {
        // SAFETY: `skip_out` is writable.
        unsafe { *skip_out = skip as u32 };
    }
    if !step_out.is_null() {
        // SAFETY: `step_out` is writable.
        unsafe { *step_out = step as u32 };
    }
    transient
}

/// C-ABI mirror of one backend vacuum hold (`HeldRel`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CBackendRelHold {
    pub db: u32,
    pub rel: u32,
    pub subxid: u32,
    pub sweep_seq: u64,
    pub settled: bool,
    pub _pad: [u8; 7],
}

/// Returns whether the backend currently has no vacuum relation holds.
pub(crate) fn sift_rs_vac_holds_empty() -> bool {
    REL_HOLDS.with(|t| t.borrow().is_empty())
}

/// Returns whether the backend already holds `(db, rel)` for vacuum.
pub(crate) fn sift_rs_vac_holds_has(db: u32, rel: u32) -> bool {
    REL_HOLDS.with(|t| t.borrow().find(db, rel).is_some())
}

/// Returns whether the backend vacuum hold table is full.
pub(crate) fn sift_rs_vac_holds_full() -> bool {
    REL_HOLDS.with(|t| t.borrow().is_full())
}

/// Pushes a new backend vacuum hold and returns its index (or `-1` if full).
pub(crate) fn sift_rs_vac_holds_push(db: u32, rel: u32, subxid: u32) -> c_int {
    REL_HOLDS.with(|t| {
        match t.borrow_mut().push(BackendRelHold {
            db,
            rel,
            subxid,
            sweep_seq: 0,
            settled: false,
        }) {
            Some(idx) => idx as c_int,
            None => -1,
        }
    })
}

/// Sets `sweep_seq` on backend vacuum hold slot `idx`.
pub(crate) fn sift_rs_vac_holds_set_seq(idx: c_int, seq: u64) {
    if idx >= 0 {
        REL_HOLDS.with(|t| t.borrow_mut().set_sweep_seq(idx as usize, seq));
    }
}

/// Gets `sweep_seq` for `(db, rel)` if held; returns `true` when found.
///
/// # Safety
/// `seq_out` must be writable when non-null.
pub(crate) unsafe fn sift_rs_vac_holds_get_seq(db: u32, rel: u32, seq_out: *mut u64) -> bool {
    REL_HOLDS.with(|t| {
        let tbl = t.borrow();
        let Some(idx) = tbl.find(db, rel) else {
            return false;
        };
        if let Some(h) = tbl.get(idx)
            && !seq_out.is_null()
        {
            // SAFETY: `seq_out` is writable.
            unsafe { *seq_out = h.sweep_seq };
        }
        true
    })
}

/// Promotes subtransaction IDs on subtransaction commit.
pub(crate) fn sift_rs_vac_holds_promote_subxact(my_subid: u32, parent_subid: u32) {
    REL_HOLDS.with(|t| t.borrow_mut().promote_subxact(my_subid, parent_subid));
}

/// Drains holds with `subxid >= min_subxid` (0 = all) into `out[0..16]`. Returns count drained.
///
/// # Safety
/// `out` must point to at least `REL_HELD_MAX` (16) writable `CBackendRelHold` entries.
pub(crate) unsafe fn sift_rs_vac_holds_drain(min_subxid: u32, out: *mut CBackendRelHold) -> c_int {
    let mut tmp = [BackendRelHold::default(); REL_HELD_MAX];
    let n = REL_HOLDS.with(|t| t.borrow_mut().drain_matching(min_subxid, &mut tmp));
    if !out.is_null() {
        for (i, h) in tmp.iter().take(n).enumerate() {
            // SAFETY: `i < REL_HELD_MAX` and `out` has capacity `REL_HELD_MAX`.
            unsafe {
                *out.add(i) = CBackendRelHold {
                    db: h.db,
                    rel: h.rel,
                    subxid: h.subxid,
                    sweep_seq: h.sweep_seq,
                    settled: h.settled,
                    _pad: [0; 7],
                };
            }
        }
    }
    n as c_int
}

/// Ends a vacuum hold for `(db, rel)`. Returns `true` if released now (writing `sweep_seq_out`).
///
/// # Safety
/// `sweep_seq_out` must be writable when non-null.
pub(crate) unsafe fn sift_rs_vac_holds_end(
    db: u32,
    rel: u32,
    succeeded: bool,
    keep_hold: bool,
    sweep_seq_out: *mut u64,
) -> bool {
    REL_HOLDS.with(|t| {
        if let Some(seq) = t.borrow_mut().end_rel(db, rel, succeeded, keep_hold) {
            if !sweep_seq_out.is_null() {
                // SAFETY: `sweep_seq_out` is writable.
                unsafe { *sweep_seq_out = seq };
            }
            true
        } else {
            false
        }
    })
}

/// Checks if the drain hold stack is full (`core/maint/drain.c`).
pub(crate) fn sift_rs_drain_stack_full() -> bool {
    DRAIN_STACK.with(|s| s.borrow().is_full())
}

/// Pushes a held database OID (0 = slot full sentinel) onto the drain stack.
pub(crate) fn sift_rs_drain_stack_push(db: u32) -> bool {
    DRAIN_STACK.with(|s| s.borrow_mut().push(db))
}

/// Pops the top database OID from the drain stack. Returns `false` if stack is empty.
///
/// # Safety
/// `db_out` must be writable when non-null.
pub(crate) unsafe fn sift_rs_drain_stack_pop(db_out: *mut u32) -> bool {
    DRAIN_STACK.with(|s| match s.borrow_mut().pop() {
        Some(db) => {
            if !db_out.is_null() {
                // SAFETY: `db_out` is writable.
                unsafe { *db_out = db };
            }
            true
        }
        None => false,
    })
}

use crate::tbc_rest_ffi::maint_db::sift_maint_db_mark_rescan;

/// Marks `db` for startup rescan under the maintenance seqlock (`sift_maint_rescan_database`).
///
/// # Safety
/// `m` must be a valid `SiftMaintShmem*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_rescan_database(m: *mut c_void, db: u32) {
    if m.is_null() {
        return;
    }
    // SAFETY: `m` is valid; calls lock-bracketed rescan marker (no PG longjmp).
    unsafe {
        sift_maint_begin(m);
        sift_maint_db_mark_rescan(m, db);
        sift_maint_end(m);
    }
}

/// Compares worker build code-id against local build code-id (`core/maint/sched_worker_build.c`).
///
/// # Safety
/// `build` and `local_build` must be readable for up to `max_len` bytes (NUL-terminated).
pub(crate) unsafe fn sift_rs_maint_build_matches(
    build: *const c_char,
    local_build: *const c_char,
    max_len: usize,
) -> bool {
    if build.is_null() || local_build.is_null() {
        return false;
    }
    for i in 0..max_len {
        // SAFETY: both buffers are valid for `max_len` bytes or up to NUL.
        let a = unsafe { *build.add(i) };
        // SAFETY: same as above.
        let b = unsafe { *local_build.add(i) };
        if a != b {
            return false;
        }
        if a == 0 {
            return true;
        }
    }
    let _ = ptr::null::<u8>();
    true
}

// ============================================================================
// Backend-local step accounting, blocker, stay-loop, and segment-switch shims
// ============================================================================

/// Begins step accounting (`sift_maint_step_begin`).
pub(crate) fn sift_rs_maint_acct_begin(wal_bytes: u64) -> bool {
    STEP_ACCT.with(|a| a.borrow_mut().begin(wal_bytes))
}

/// Ends step accounting (`sift_maint_step_end`), writing `peak_aux_workers` when non-null.
///
/// # Safety
/// `peak_aux_out` must be null or writable.
pub(crate) unsafe fn sift_rs_maint_acct_end(peak_aux_out: *mut c_int) -> bool {
    let (was, peak) = STEP_ACCT.with(|a| a.borrow_mut().end());
    if !peak_aux_out.is_null() {
        // SAFETY: caller guarantees `peak_aux_out` is writable.
        unsafe { *peak_aux_out = peak };
    }
    was
}

/// Marks the start of a paced scheduler step (`paced_step`).
pub(crate) fn sift_rs_maint_acct_start_paced(started_at: i64) {
    STEP_ACCT.with(|a| a.borrow_mut().start_paced(started_at));
}

/// Marks the end of a paced scheduler step; writes `(started_at, written, wal_at)` when non-null.
///
/// # Safety
/// Out pointers must be null or writable.
pub(crate) unsafe fn sift_rs_maint_acct_stop_paced(
    started_out: *mut i64,
    written_out: *mut u64,
    wal_at_out: *mut u64,
) -> bool {
    let (was, started, written, wal_at) = STEP_ACCT.with(|a| a.borrow_mut().stop_paced());
    if !started_out.is_null() {
        // SAFETY: caller guarantees `started_out` is writable.
        unsafe { *started_out = started };
    }
    if !written_out.is_null() {
        // SAFETY: caller guarantees `written_out` is writable.
        unsafe { *written_out = written };
    }
    if !wal_at_out.is_null() {
        // SAFETY: caller guarantees `wal_at_out` is writable.
        unsafe { *wal_at_out = wal_at };
    }
    was
}

/// Updates `(phase, done, total)` when stepping (`sift_maint_stage`).
pub(crate) fn sift_rs_maint_acct_set_stage(phase: u32, done: u64, total: u64) -> bool {
    STEP_ACCT.with(|a| a.borrow_mut().set_stage(phase, done, total))
}

/// Updates `phase` when stepping (`sift_maint_set_phase`).
pub(crate) fn sift_rs_maint_acct_set_phase(phase: u32) -> bool {
    STEP_ACCT.with(|a| a.borrow_mut().set_phase(phase))
}

/// Notes written bytes (`sift_maint_written`).
pub(crate) fn sift_rs_maint_acct_note_written(bytes: u64) {
    STEP_ACCT.with(|a| a.borrow_mut().note_written(bytes));
}

/// Notes a cut (`sift_maint_step_note_cut`).
pub(crate) fn sift_rs_maint_acct_note_cut() {
    STEP_ACCT.with(|a| a.borrow_mut().note_cut());
}

/// Notes object bytes (`sift_maint_objects`); returns true if stepping.
pub(crate) fn sift_rs_maint_acct_note_objects(bytes: u64) -> bool {
    STEP_ACCT.with(|a| a.borrow_mut().note_objects(bytes))
}

/// Adjusts auxiliary workers (`sift_maint_aux_workers`); returns true if stepping.
pub(crate) fn sift_rs_maint_acct_note_aux_workers(change: c_int) -> bool {
    STEP_ACCT.with(|a| a.borrow_mut().note_aux_workers(change))
}

/// Returns whether step accounting is active (`sift_maint_step_active`).
pub(crate) fn sift_rs_maint_acct_active() -> bool {
    STEP_ACCT.with(|a| a.borrow().accounting)
}

/// Returns whether the current step made progress (`sift_maint_step_progressed`).
pub(crate) fn sift_rs_maint_acct_progressed() -> bool {
    STEP_ACCT.with(|a| a.borrow().progressed())
}

/// Returns bytes spent by the current step (`sift_maint_step_bytes`).
pub(crate) fn sift_rs_maint_acct_step_bytes(cur_wal: u64) -> u64 {
    STEP_ACCT.with(|a| a.borrow().step_bytes(cur_wal))
}

/// Checks whether the byte budget alone is exhausted (`sift_maint_step_spent` fast path).
pub(crate) fn sift_rs_maint_acct_budget_spent(budget: u64, cur_wal: u64) -> bool {
    STEP_ACCT.with(|a| a.borrow_mut().budget_spent(budget, cur_wal))
}

/// Checks whether a write of `bytes` fits within `budget` (`step_can_write`).
pub(crate) fn sift_rs_maint_acct_can_write(
    budget: u64,
    bytes: u64,
    indivisible: bool,
    started: u64,
    cur_wal: u64,
    commit: bool,
) -> bool {
    STEP_ACCT.with(|a| {
        a.borrow_mut()
            .can_write(budget, bytes, indivisible, started, cur_wal, commit)
    })
}

/// Records skip reason and unsettled horizon (`sift_maint_skip_until`).
pub(crate) fn sift_rs_maint_acct_note_skip(why: u32, horizon: u64) {
    STEP_ACCT.with(|a| a.borrow_mut().note_skip(why, horizon));
}

/// Computes the final skip reason (`skip_of`).
pub(crate) fn sift_rs_maint_acct_skip_of(outcome: u32) -> u32 {
    STEP_ACCT.with(|a| a.borrow().skip_of(outcome))
}

/// Normalizes a raw paced-step outcome (`paced_step`).
pub(crate) fn sift_rs_maint_acct_finalize_outcome(
    raw_outcome: u32,
    lock_yielded: bool,
    cap_yielded: bool,
) -> u32 {
    STEP_ACCT.with(|a| {
        a.borrow_mut()
            .finalize_outcome(raw_outcome, lock_yielded, cap_yielded)
    })
}

/// Consumes `last_yielded` for `host_pace`.
pub(crate) fn sift_rs_maint_acct_take_last_yielded() -> bool {
    STEP_ACCT.with(|a| a.borrow_mut().take_last_yielded())
}

/// Reads current step-progress fields for `step_progress` / `paced_step`.
///
/// # Safety
/// Every non-null out pointer must be writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_maint_acct_snapshot(
    cur_wal: u64,
    phase_out: *mut u32,
    done_out: *mut u64,
    total_out: *mut u64,
    written_out: *mut u64,
    objects_out: *mut u64,
    wal_delta_out: *mut u64,
    aux_out: *mut c_int,
    horizon_out: *mut u64,
) -> bool {
    STEP_ACCT.with(|cell| {
        let a = cell.borrow();
        // SAFETY: caller guarantees each non-null out pointer is writable.
        unsafe {
            if !phase_out.is_null() {
                *phase_out = a.phase;
            }
            if !done_out.is_null() {
                *done_out = a.done;
            }
            if !total_out.is_null() {
                *total_out = a.total;
            }
            if !written_out.is_null() {
                *written_out = a.written;
            }
            if !objects_out.is_null() {
                *objects_out = a.objects;
            }
            if !wal_delta_out.is_null() {
                *wal_delta_out = a.wal_delta(cur_wal);
            }
            if !aux_out.is_null() {
                *aux_out = a.aux_workers;
            }
            if !horizon_out.is_null() {
                *horizon_out = a.unsettled_horizon;
            }
        }
        a.stepping
    })
}

/// Computes estimated page write cost (`sift_maint_page_write_cost`).
pub(crate) fn sift_rs_maint_page_write_cost(
    pages: u64,
    needs_wal: bool,
    blcksz: u64,
    xlog_image: u64,
) -> u64 {
    page_write_cost(pages, needs_wal, blcksz, xlog_image)
}

/// Classifies unconnected worker exit (`unconnected_why`).
pub(crate) fn sift_rs_maint_classify_unconnected(
    terminated: bool,
    db_valid: bool,
    sqlstate: c_int,
) -> u32 {
    classify_unconnected(terminated, db_valid, sqlstate) as u32
}

/// Returns static NUL-terminated blocker reason slug (`sift_maint_blocker_reason`) or null.
pub(crate) fn sift_rs_maint_blocker_slug(
    max_workers: c_int,
    has_table: bool,
    launcher_registered: bool,
    launcher_val: u32,
    launcher_async: u32,
    reset_async_off: bool,
    effective_max: c_int,
) -> *const c_char {
    match maint_blocker_slug(
        max_workers,
        has_table,
        launcher_registered,
        launcher_val,
        launcher_async,
        reset_async_off,
        effective_max,
    ) {
        Some("workers_disabled") => c"workers_disabled".as_ptr(),
        Some("launcher_unavailable") => c"launcher_unavailable".as_ptr(),
        Some("async_disabled") => c"async_disabled".as_ptr(),
        Some("worker_capacity") => c"worker_capacity".as_ptr(),
        _ => ptr::null(),
    }
}

/// Computes F1 backoff in ms (`sift_maint_kind_backoff_ms`).
pub(crate) fn sift_rs_maint_f1_backoff_ms(
    meta_flags: u32,
    naptime_ms: i64,
    p0_drain: bool,
    backoff_limit_ms: i64,
) -> i64 {
    kind_backoff_ms(
        meta_flags & META_FAILURES_MASK,
        naptime_ms,
        p0_drain,
        backoff_limit_ms,
    )
}

/// Computes F1 retry timestamp in us (`sift_maint_f1_retry_at`).
pub(crate) fn sift_rs_maint_f1_retry_at(
    maint_requested_at: i64,
    meta_flags: u32,
    naptime_ms: i64,
    p0_drain: bool,
    backoff_limit_ms: i64,
) -> i64 {
    f1_retry_at_us(
        maint_requested_at,
        meta_flags,
        naptime_ms,
        p0_drain,
        backoff_limit_ms,
    )
}

/// Checks F1 backoff (`sift_maint_in_kind_backoff`).
pub(crate) fn sift_rs_maint_f1_in_backoff(
    now_us: i64,
    maint_requested_at: i64,
    meta_flags: u32,
    naptime_ms: i64,
    p0_drain: bool,
    backoff_limit_ms: i64,
) -> bool {
    f1_in_kind_backoff(
        now_us,
        maint_requested_at,
        meta_flags,
        naptime_ms,
        p0_drain,
        backoff_limit_ms,
    )
}

/// Evaluates whether `sift_maint_request_worker` should start or schedule retry.
///
/// # Safety
/// `retry_at_out` must be null or writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_maint_eval_request_worker(
    now_us: i64,
    maint_requested_at: i64,
    meta_flags: u32,
    naptime_ms: i64,
    stays: bool,
    p0: bool,
    backoff_limit_ms: i64,
    index_out: bool,
    retry_at_out: *mut i64,
) -> bool {
    let (start, retry_at) = eval_request_worker(
        now_us,
        maint_requested_at,
        meta_flags,
        naptime_ms,
        stays,
        p0,
        backoff_limit_ms,
        index_out,
    );
    if !retry_at_out.is_null() {
        // SAFETY: caller guarantees `retry_at_out` is writable.
        unsafe { *retry_at_out = retry_at };
    }
    start
}

/// Advances one round of `sift_maint_worker_stay`; returns true to nap for `*nap_out` ms, false to exit.
///
/// # Safety
/// `look_ms_io`, `idle_io`, and `nap_out` must be writable.
pub(crate) unsafe fn sift_rs_maint_stay_next_nap(
    look_ms_io: *mut i64,
    idle_io: *mut c_int,
    worked: bool,
    last_res: u32,
    left_ms: i64,
    yielded: bool,
    nap_out: *mut i64,
) -> bool {
    if look_ms_io.is_null() || idle_io.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `look_ms_io` and `idle_io` are valid and writable.
    let mut pol = unsafe {
        StayLoopPolicy {
            look_ms: *look_ms_io,
            idle: *idle_io,
        }
    };
    let res = pol.next_nap(worked, last_res, left_ms, yielded);
    // SAFETY: writes updated loop state back to caller.
    unsafe {
        *look_ms_io = pol.look_ms;
        *idle_io = pol.idle;
        if let Some(nap) = res {
            if !nap_out.is_null() {
                *nap_out = nap;
            }
            return true;
        }
    }
    false
}

/// Replaces old segments with new segments in `segs[..cur_len]` (`sift_maint_switch_segments`).
/// Returns `false` if inserting `new_segs` would exceed `max_segs`.
///
/// # Safety
/// `segs` must be readable for `cur_len` and writable for `cur_len + (neu != null) + nmore`
/// entries when `overflow == false`; `old_gens` readable for `nold`; `neu`/`more` valid when non-null.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_maint_switch_segments(
    segs: *mut CSiftSegEntry,
    cur_len: c_int,
    max_segs: c_int,
    old_gens: *const u64,
    nold: c_int,
    neu: *const CSiftSegEntry,
    more: *const CSiftSegEntry,
    nmore: c_int,
    new_len_out: *mut c_int,
    insert_at_out: *mut c_int,
    ndocs_io: *mut u64,
    sum_dl_io: *mut u64,
) -> bool {
    let cur_n = cur_len.max(0) as usize;
    let old_n = nold.max(0) as usize;
    let more_n = nmore.max(0) as usize;
    // SAFETY: `segs` has `cur_n` readable elements; `old_gens` has `old_n` readable elements.
    let cur = unsafe { opt_slice(segs, cur_n) };
    // SAFETY: `old_gens` has `old_n` readable elements.
    let old = unsafe { opt_slice(old_gens, old_n) };
    let mut new_vec = Vec::with_capacity(usize::from(!neu.is_null()) + more_n);
    if !neu.is_null() {
        // SAFETY: `neu` points to one valid `CSiftSegEntry`.
        new_vec.push(unsafe { *neu });
        if more_n > 0 {
            // SAFETY: `more` points to `more_n` readable `CSiftSegEntry` elements.
            new_vec.extend_from_slice(unsafe { opt_slice(more, more_n) });
        }
    }
    let (out, outcome) = switch_segments(cur, old, &new_vec, max_segs.max(0) as usize);
    if !segs.is_null() && !out.is_empty() {
        // SAFETY: `out.len() <= cur_n + new_vec.len()`, which fits caller's working directory buffer.
        unsafe { ptr::copy_nonoverlapping(out.as_ptr(), segs, out.len()) };
    }
    // SAFETY: caller provides valid writable out pointers when non-null.
    unsafe {
        if !ndocs_io.is_null() {
            *ndocs_io = (*ndocs_io)
                .wrapping_sub(outcome.sub_ndocs)
                .wrapping_add(outcome.add_ndocs);
        }
        if !sum_dl_io.is_null() {
            *sum_dl_io = (*sum_dl_io)
                .wrapping_sub(outcome.sub_sum_dl)
                .wrapping_add(outcome.add_sum_dl);
        }
        if !new_len_out.is_null() {
            *new_len_out = outcome.new_len as c_int;
        }
        if !insert_at_out.is_null() {
            *insert_at_out = outcome.insert_at as c_int;
        }
    }
    !outcome.overflow
}
