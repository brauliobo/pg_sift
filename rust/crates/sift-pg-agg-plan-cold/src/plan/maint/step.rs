use core::cell::RefCell;
use core::ffi::{CStr, c_char, c_int};
use sift_maint::step_acct::{
    EvalRequestWorkerArgs, META_FAILURES_MASK, SegmentSwitchOutcome, StayLoopPolicy, StepAccountant,
    eval_request_worker, f1_in_kind_backoff, f1_retry_at_us, maint_blocker_slug, page_write_cost, switch_segments,
};
pub use sift_maint::step_policy::{BackendRelHold, REL_HELD_MAX};
use sift_maint::step_policy::{
    BackendRelHoldTable, DrainHoldStack, StepLockWatch, classify_pg_step_error, kind_backoff_ms,
    step_uses_row_exclusive_lock,
};
pub use sift_maint::types::{SkipReason, StepOutcome};
use sift_pg_agg_abi::sys::shm_maint::{SIFT_MAINT_DEFER_STARVE_US, SIFT_TIER_P2};
use sift_pg_base::abi::engine::CSiftSegEntry;
sift_pg_base::pg_backend_local! {
    static STEP_WATCH: RefCell<StepLockWatch> = const { RefCell::new(StepLockWatch::new()) };
    static STEP_ACCT: RefCell<StepAccountant> = const { RefCell::new(StepAccountant::new()) };
    static REL_HOLDS: RefCell<BackendRelHoldTable> = const { RefCell::new(BackendRelHoldTable::new()) };
    static DRAIN_STACK: RefCell<DrainHoldStack> = const { RefCell::new(DrainHoldStack::new()) };
}
pub fn sift_rs_maint_step_watch_list(rels: &mut [u32]) -> usize {
    STEP_WATCH.with(|w| {
        let w = w.borrow();
        let n = w.nrels.min(rels.len());
        rels[..n].copy_from_slice(&w.rels[..n]);
        n
    })
}
pub fn sift_rs_maint_classify_pg_error(sqlerrcode: c_int, message: Option<&CStr>) -> (SkipReason, StepOutcome, bool) {
    let (has_quar, has_reloc, has_build_mismatch) = message.map_or((false, false, false), |msg| {
        let s = msg.to_string_lossy();
        (s.contains("quarantined"), s.contains("relocation"), s.contains("differs from build"))
    });
    classify_pg_step_error(sqlerrcode, has_quar, has_reloc, has_build_mismatch)
}
pub fn sift_rs_vac_holds_push(db: u32, rel: u32, subxid: u32) -> c_int {
    REL_HOLDS.with(|t| match t.borrow_mut().push(BackendRelHold { db, rel, subxid, sweep_seq: 0, settled: false }) {
        Some(idx) => idx as i32,
        None => -1,
    })
}
pub fn sift_rs_vac_holds_set_seq(idx: c_int, seq: u64) {
    if idx >= 0 {
        REL_HOLDS.with(|t| t.borrow_mut().set_sweep_seq(idx as usize, seq));
    }
}
pub fn sift_rs_vac_holds_get_seq(db: u32, rel: u32, seq_out: &mut u64) -> bool {
    REL_HOLDS.with(|t| {
        let tbl = t.borrow();
        let Some(idx) = tbl.find(db, rel) else {
            return false;
        };
        if let Some(h) = tbl.get(idx) {
            *seq_out = h.sweep_seq;
        }
        true
    })
}
pub fn sift_rs_vac_holds_drain(min_subxid: u32, dst: &mut [BackendRelHold; REL_HELD_MAX]) -> usize {
    REL_HOLDS.with(|t| t.borrow_mut().drain_matching(min_subxid, dst))
}
pub fn sift_rs_vac_holds_end(db: u32, rel: u32, succeeded: bool, keep_hold: bool, sweep_seq_out: &mut u64) -> bool {
    REL_HOLDS.with(|t| {
        if let Some(seq) = t.borrow_mut().end_rel(db, rel, succeeded, keep_hold) {
            *sweep_seq_out = seq;
            true
        } else {
            false
        }
    })
}
pub fn sift_rs_drain_stack_pop(db_out: &mut u32) -> bool {
    DRAIN_STACK.with(|s| match s.borrow_mut().pop() {
        Some(db) => {
            *db_out = db;
            true
        }
        None => false,
    })
}
pub fn sift_rs_maint_build_matches(build: &[c_char], local_build: &[c_char]) -> bool {
    for (&a, &b) in build.iter().zip(local_build.iter()) {
        if a != b {
            return false;
        }
        if a == 0 {
            return true;
        }
    }
    true
}
pub fn sift_rs_maint_acct_end(peak_aux_out: &mut c_int) -> bool {
    let (was, peak) = STEP_ACCT.with(|a| a.borrow_mut().end());
    *peak_aux_out = peak;
    was
}
/// Ends the accounting of a step: whether one ran, when it began, what it wrote and where the WAL was.
pub fn sift_rs_maint_acct_stop_paced() -> (bool, i64, u64, u64) {
    STEP_ACCT.with(|a| a.borrow_mut().stop_paced())
}
/// What the current step has done so far.
#[derive(Clone, Copy, Debug)]
pub struct StepSnapshot {
    pub stepping: bool,
    pub phase: u32,
    pub done: u64,
    pub total: u64,
    pub written: u64,
    pub objects: u64,
    pub wal_delta: u64,
    pub aux_workers: c_int,
    pub horizon: u64,
}
pub fn sift_rs_maint_acct_snapshot(cur_wal: u64) -> StepSnapshot {
    STEP_ACCT.with(|cell| {
        let a = cell.borrow();
        StepSnapshot {
            stepping: a.stepping,
            phase: a.phase,
            done: a.done,
            total: a.total,
            written: a.written,
            objects: a.objects,
            wal_delta: a.wal_delta(cur_wal),
            aux_workers: a.aux_workers,
            horizon: a.unsettled_horizon,
        }
    })
}
pub fn sift_rs_maint_blocker_slug(
    max_workers: c_int,
    has_table: bool,
    launcher_registered: bool,
    launcher_val: u32,
    launcher_async: u32,
    reset_async_off: bool,
    effective_max: c_int,
) -> Option<&'static CStr> {
    match maint_blocker_slug(
        max_workers,
        has_table,
        launcher_registered,
        launcher_val,
        launcher_async,
        reset_async_off,
        effective_max,
    ) {
        Some("workers_disabled") => Some(c"workers_disabled"),
        Some("launcher_unavailable") => Some(c"launcher_unavailable"),
        Some("async_disabled") => Some(c"async_disabled"),
        Some("worker_capacity") => Some(c"worker_capacity"),
        _ => None,
    }
}
#[derive(Debug)]
pub struct SiftRsMaintEvalRequestWorkerArgs<'a0> {
    pub now_us: i64,
    pub maint_requested_at: i64,
    pub meta_flags: u32,
    pub naptime_ms: i64,
    pub stays: bool,
    pub p0: bool,
    pub backoff_limit_ms: i64,
    pub index_out: bool,
    pub retry_at_out: &'a0 mut i64,
}
pub fn sift_rs_maint_eval_request_worker(
    SiftRsMaintEvalRequestWorkerArgs {
        now_us,
        maint_requested_at,
        meta_flags,
        naptime_ms,
        stays,
        p0,
        backoff_limit_ms,
        index_out,
        retry_at_out,
    }: SiftRsMaintEvalRequestWorkerArgs<'_>,
) -> bool {
    let (start, retry_at) = eval_request_worker(EvalRequestWorkerArgs {
        now_us,
        maint_requested_at,
        meta_flags,
        naptime_ms,
        stays,
        p0,
        backoff_limit_ms,
        index_out,
    });
    *retry_at_out = retry_at;
    start
}
pub fn sift_rs_maint_stay_next_nap(
    look_ms_io: &mut i64,
    idle_io: &mut c_int,
    worked: bool,
    last_res: u32,
    left_ms: i64,
    yielded: bool,
    nap_out: &mut i64,
) -> bool {
    let mut pol = StayLoopPolicy { look_ms: *look_ms_io, idle: *idle_io };
    let res = pol.next_nap(worked, last_res, left_ms, yielded);
    *look_ms_io = pol.look_ms;
    *idle_io = pol.idle;
    if let Some(nap) = res {
        *nap_out = nap;
        return true;
    }
    false
}
pub fn sift_rs_maint_switch_segments(
    cur: &[CSiftSegEntry],
    max_segs: usize,
    old_gens: &[u64],
    neu: Option<&CSiftSegEntry>,
    more: &[CSiftSegEntry],
) -> (Vec<CSiftSegEntry>, SegmentSwitchOutcome) {
    let mut new_vec = Vec::with_capacity(usize::from(neu.is_some()) + more.len());
    if let Some(first) = neu {
        new_vec.push(*first);
        new_vec.extend_from_slice(more);
    }
    switch_segments(cur, old_gens, &new_vec, max_segs)
}
pub fn sift_maint_step_cold_admitted() -> bool {
    STEP_WATCH.with(|w| w.borrow().cold_admitted)
}
pub fn sift_maint_step_lock_yielded() -> bool {
    STEP_WATCH.with(|w| w.borrow().lock_yielded)
}
pub fn sift_maint_step_cap_yielded() -> bool {
    STEP_WATCH.with(|w| w.borrow().cap_yielded)
}
pub fn sift_rs_maint_step_cold_paced(tier: u32, first_due: i64, now: i64) -> bool {
    tier >= SIFT_TIER_P2 && (now - first_due) < SIFT_MAINT_DEFER_STARVE_US
}
pub fn sift_rs_maint_step_uses_row_excl(kind: u32, part_id: u64) -> bool {
    step_uses_row_exclusive_lock(kind, part_id)
}
pub fn sift_rs_vac_holds_empty() -> bool {
    REL_HOLDS.with(|t| t.borrow().is_empty())
}
pub fn sift_rs_vac_holds_has(db: u32, rel: u32) -> bool {
    REL_HOLDS.with(|t| t.borrow().find(db, rel).is_some())
}
pub fn sift_rs_vac_holds_full() -> bool {
    REL_HOLDS.with(|t| t.borrow().is_full())
}
pub fn sift_rs_drain_stack_full() -> bool {
    DRAIN_STACK.with(|s| s.borrow().is_full())
}
pub fn sift_rs_drain_stack_push(db: u32) -> bool {
    DRAIN_STACK.with(|s| s.borrow_mut().push(db))
}
pub fn sift_rs_maint_acct_begin(wal_bytes: u64) -> bool {
    STEP_ACCT.with(|a| a.borrow_mut().begin(wal_bytes))
}
pub fn sift_rs_maint_acct_set_stage(phase: u32, done: u64, total: u64) -> bool {
    STEP_ACCT.with(|a| a.borrow_mut().set_stage(phase, done, total))
}
pub fn sift_rs_maint_acct_set_phase(phase: u32) -> bool {
    STEP_ACCT.with(|a| a.borrow_mut().set_phase(phase))
}
pub fn sift_rs_maint_acct_note_objects(bytes: u64) -> bool {
    STEP_ACCT.with(|a| a.borrow_mut().note_objects(bytes))
}
pub fn sift_rs_maint_acct_note_aux_workers(change: c_int) -> bool {
    STEP_ACCT.with(|a| a.borrow_mut().note_aux_workers(change))
}
pub fn sift_rs_maint_acct_active() -> bool {
    STEP_ACCT.with(|a| a.borrow().accounting)
}
pub fn sift_rs_maint_acct_progressed() -> bool {
    STEP_ACCT.with(|a| a.borrow().progressed())
}
pub fn sift_rs_maint_acct_step_bytes(cur_wal: u64) -> u64 {
    STEP_ACCT.with(|a| a.borrow().step_bytes(cur_wal))
}
pub fn sift_rs_maint_acct_budget_spent(budget: u64, cur_wal: u64) -> bool {
    STEP_ACCT.with(|a| a.borrow_mut().budget_spent(budget, cur_wal))
}
pub fn sift_rs_maint_acct_can_write(
    budget: u64,
    bytes: u64,
    indivisible: bool,
    started: u64,
    cur_wal: u64,
    commit: bool,
) -> bool {
    STEP_ACCT.with(|a| a.borrow_mut().can_write(budget, bytes, indivisible, started, cur_wal, commit))
}
pub fn sift_rs_maint_acct_skip_of(outcome: u32) -> u32 {
    STEP_ACCT.with(|a| a.borrow().skip_of(outcome))
}
pub fn sift_rs_maint_acct_finalize_outcome(raw_outcome: u32, lock_yielded: bool, cap_yielded: bool) -> u32 {
    STEP_ACCT.with(|a| a.borrow_mut().finalize_outcome(raw_outcome, lock_yielded, cap_yielded))
}
pub fn sift_rs_maint_acct_take_last_yielded() -> bool {
    STEP_ACCT.with(|a| a.borrow_mut().take_last_yielded())
}
pub fn sift_rs_maint_page_write_cost(pages: u64, needs_wal: bool, blcksz: u64, xlog_image: u64) -> u64 {
    page_write_cost(pages, needs_wal, blcksz, xlog_image)
}
pub fn sift_rs_maint_f1_backoff_ms(meta_flags: u32, naptime_ms: i64, p0_drain: bool, backoff_limit_ms: i64) -> i64 {
    kind_backoff_ms(meta_flags & META_FAILURES_MASK, naptime_ms, p0_drain, backoff_limit_ms)
}
pub fn sift_rs_maint_f1_retry_at(
    maint_requested_at: i64,
    meta_flags: u32,
    naptime_ms: i64,
    p0_drain: bool,
    backoff_limit_ms: i64,
) -> i64 {
    f1_retry_at_us(maint_requested_at, meta_flags, naptime_ms, p0_drain, backoff_limit_ms)
}
pub fn sift_rs_maint_f1_in_backoff(
    now_us: i64,
    maint_requested_at: i64,
    meta_flags: u32,
    naptime_ms: i64,
    p0_drain: bool,
    backoff_limit_ms: i64,
) -> bool {
    f1_in_kind_backoff(now_us, maint_requested_at, meta_flags, naptime_ms, p0_drain, backoff_limit_ms)
}
pub fn sift_maint_step_lock_reset() {
    STEP_WATCH.with(|w| w.borrow_mut().reset());
}
pub fn sift_rs_maint_step_set_cold_admitted(val: bool) {
    STEP_WATCH.with(|w| w.borrow_mut().cold_admitted = val);
}
pub fn sift_rs_maint_step_set_lock_yielded(val: bool) {
    STEP_WATCH.with(|w| w.borrow_mut().lock_yielded = val);
}
pub fn sift_rs_maint_step_set_cap_yielded(val: bool) {
    STEP_WATCH.with(|w| w.borrow_mut().cap_yielded = val);
}
pub fn sift_rs_maint_step_watch_add(relid: u32) {
    STEP_WATCH.with(|w| w.borrow_mut().watch(relid));
}
pub fn sift_rs_vac_holds_promote_subxact(my_subid: u32, parent_subid: u32) {
    REL_HOLDS.with(|t| t.borrow_mut().promote_subxact(my_subid, parent_subid));
}
pub fn sift_rs_maint_acct_start_paced(started_at: i64) {
    STEP_ACCT.with(|a| a.borrow_mut().start_paced(started_at));
}
pub fn sift_rs_maint_acct_note_written(bytes: u64) {
    STEP_ACCT.with(|a| a.borrow_mut().note_written(bytes));
}
pub fn sift_rs_maint_acct_note_cut() {
    STEP_ACCT.with(|a| a.borrow_mut().note_cut());
}
pub fn sift_rs_maint_acct_note_skip(why: u32, horizon: u64) {
    STEP_ACCT.with(|a| a.borrow_mut().note_skip(why, horizon));
}
