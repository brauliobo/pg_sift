use crate::guard::opt_slice;
use crate::hooks::{sift_maint_begin, sift_maint_end};
use core::cell::RefCell;
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use sift_maint::step_acct::{
    EvalRequestWorkerArgs, META_FAILURES_MASK, StayLoopPolicy, StepAccountant,
    classify_unconnected, eval_request_worker, f1_in_kind_backoff, f1_retry_at_us,
    maint_blocker_slug, page_write_cost, switch_segments,
};
use sift_maint::step_policy::{
    BackendRelHold, BackendRelHoldTable, DrainHoldStack, REL_HELD_MAX, StepLockWatch,
    classify_pg_step_error, kind_backoff_ms, step_uses_row_exclusive_lock,
};
use sift_pg_agg_abi::sys::shm_maint::{SIFT_MAINT_DEFER_STARVE_US, SIFT_TIER_P2};
use sift_pg_base::abi::engine::CSiftSegEntry;
sift_pg_base::pg_backend_local! {
    static STEP_WATCH: RefCell<StepLockWatch> = const { RefCell::new(StepLockWatch::new()) };
    static STEP_ACCT: RefCell<StepAccountant> = const { RefCell::new(StepAccountant::new()) };
    static REL_HOLDS: RefCell<BackendRelHoldTable> = const { RefCell::new(BackendRelHoldTable::new()) };
    static DRAIN_STACK: RefCell<DrainHoldStack> = const { RefCell::new(DrainHoldStack::new()) };
}
pub fn sift_maint_step_lock_reset() {
    STEP_WATCH.with(|w| w.borrow_mut().reset());
}
pub fn sift_maint_step_cold_admitted() -> bool {
    STEP_WATCH.with(|w| w.borrow().cold_admitted)
}
pub fn sift_rs_maint_step_set_cold_admitted(val: bool) {
    STEP_WATCH.with(|w| w.borrow_mut().cold_admitted = val);
}
pub fn sift_maint_step_lock_yielded() -> bool {
    STEP_WATCH.with(|w| w.borrow().lock_yielded)
}
pub fn sift_rs_maint_step_set_lock_yielded(val: bool) {
    STEP_WATCH.with(|w| w.borrow_mut().lock_yielded = val);
}
pub fn sift_maint_step_cap_yielded() -> bool {
    STEP_WATCH.with(|w| w.borrow().cap_yielded)
}
pub fn sift_rs_maint_step_set_cap_yielded(val: bool) {
    STEP_WATCH.with(|w| w.borrow_mut().cap_yielded = val);
}
pub fn sift_rs_maint_step_watch_add(relid: u32) {
    STEP_WATCH.with(|w| w.borrow_mut().watch(relid));
}
pub unsafe fn sift_rs_maint_step_watch_list(out: *mut u32) -> c_int {
    STEP_WATCH.with(|w| {
        let w = w.borrow();
        for i in 0..w.nrels {
            unsafe { *out.add(i) = w.rels[i] };
        }
        w.nrels as i32
    })
}
pub fn sift_rs_maint_step_cold_paced(tier: u32, first_due: i64, now: i64) -> bool {
    tier >= SIFT_TIER_P2 && (now - first_due) < SIFT_MAINT_DEFER_STARVE_US
}
pub fn sift_rs_maint_step_uses_row_excl(kind: u32, part_id: u64) -> bool {
    step_uses_row_exclusive_lock(kind, part_id)
}
pub unsafe fn sift_rs_maint_classify_pg_error(
    sqlerrcode: c_int,
    message: *const c_char,
    skip_out: &mut u32,
    step_out: &mut u32,
) -> bool {
    let (has_quar, has_reloc, has_build_mismatch) = if message.is_null() {
        (false, false, false)
    } else {
        let s = unsafe { CStr::from_ptr(message) }.to_string_lossy();
        (
            s.contains("quarantined"),
            s.contains("relocation"),
            s.contains("differs from build"),
        )
    };
    let (skip, step, transient) =
        classify_pg_step_error(sqlerrcode, has_quar, has_reloc, has_build_mismatch);
    *skip_out = skip as u32;
    *step_out = step as u32;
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
pub fn sift_rs_vac_holds_empty() -> bool {
    REL_HOLDS.with(|t| t.borrow().is_empty())
}
pub fn sift_rs_vac_holds_has(db: u32, rel: u32) -> bool {
    REL_HOLDS.with(|t| t.borrow().find(db, rel).is_some())
}
pub fn sift_rs_vac_holds_full() -> bool {
    REL_HOLDS.with(|t| t.borrow().is_full())
}
pub fn sift_rs_vac_holds_push(db: u32, rel: u32, subxid: u32) -> c_int {
    REL_HOLDS.with(|t| {
        match t.borrow_mut().push(BackendRelHold {
            db,
            rel,
            subxid,
            sweep_seq: 0,
            settled: false,
        }) {
            Some(idx) => idx as i32,
            None => -1,
        }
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
pub fn sift_rs_vac_holds_promote_subxact(my_subid: u32, parent_subid: u32) {
    REL_HOLDS.with(|t| t.borrow_mut().promote_subxact(my_subid, parent_subid));
}
pub unsafe fn sift_rs_vac_holds_drain(min_subxid: u32, out: *mut CBackendRelHold) -> c_int {
    let mut tmp = [BackendRelHold::default(); REL_HELD_MAX];
    let n = REL_HOLDS.with(|t| t.borrow_mut().drain_matching(min_subxid, &mut tmp));
    if !out.is_null() {
        for (i, h) in tmp.iter().take(n).enumerate() {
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
    n as i32
}
pub fn sift_rs_vac_holds_end(
    db: u32,
    rel: u32,
    succeeded: bool,
    keep_hold: bool,
    sweep_seq_out: &mut u64,
) -> bool {
    REL_HOLDS.with(|t| {
        if let Some(seq) = t.borrow_mut().end_rel(db, rel, succeeded, keep_hold) {
            *sweep_seq_out = seq;
            true
        } else {
            false
        }
    })
}
pub fn sift_rs_drain_stack_full() -> bool {
    DRAIN_STACK.with(|s| s.borrow().is_full())
}
pub fn sift_rs_drain_stack_push(db: u32) -> bool {
    DRAIN_STACK.with(|s| s.borrow_mut().push(db))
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
use crate::hooks::sift_maint_db_mark_rescan;
pub unsafe extern "C" fn sift_maint_rescan_database(m: *mut sift_abi::HostMaintTable, db: u32) {
    if m.is_null() {
        return;
    }
    unsafe {
        sift_maint_begin(m);
        sift_maint_db_mark_rescan(m, db);
        sift_maint_end(m);
    }
}
pub unsafe fn sift_rs_maint_build_matches(
    build: *const c_char,
    local_build: *const c_char,
    max_len: usize,
) -> bool {
    unsafe {
        if build.is_null() || local_build.is_null() {
            return false;
        }
        for (i, &a) in opt_slice(build, max_len).iter().enumerate() {
            let b = *local_build.add(i);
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
}
pub fn sift_rs_maint_acct_begin(wal_bytes: u64) -> bool {
    STEP_ACCT.with(|a| a.borrow_mut().begin(wal_bytes))
}
pub fn sift_rs_maint_acct_end(peak_aux_out: &mut c_int) -> bool {
    let (was, peak) = STEP_ACCT.with(|a| a.borrow_mut().end());
    *peak_aux_out = peak;
    was
}
pub fn sift_rs_maint_acct_start_paced(started_at: i64) {
    STEP_ACCT.with(|a| a.borrow_mut().start_paced(started_at));
}
pub unsafe fn sift_rs_maint_acct_stop_paced(
    started_out: *mut i64,
    written_out: *mut u64,
    wal_at_out: *mut u64,
) -> bool {
    unsafe {
        let (was, started, written, wal_at) = STEP_ACCT.with(|a| a.borrow_mut().stop_paced());
        sift_pg_base::guard::write_opt(started_out, started);
        sift_pg_base::guard::write_opt(written_out, written);
        sift_pg_base::guard::write_opt(wal_at_out, wal_at);
        was
    }
}
pub fn sift_rs_maint_acct_set_stage(phase: u32, done: u64, total: u64) -> bool {
    STEP_ACCT.with(|a| a.borrow_mut().set_stage(phase, done, total))
}
pub fn sift_rs_maint_acct_set_phase(phase: u32) -> bool {
    STEP_ACCT.with(|a| a.borrow_mut().set_phase(phase))
}
pub fn sift_rs_maint_acct_note_written(bytes: u64) {
    STEP_ACCT.with(|a| a.borrow_mut().note_written(bytes));
}
pub fn sift_rs_maint_acct_note_cut() {
    STEP_ACCT.with(|a| a.borrow_mut().note_cut());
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
    STEP_ACCT.with(|a| {
        a.borrow_mut()
            .can_write(budget, bytes, indivisible, started, cur_wal, commit)
    })
}
pub fn sift_rs_maint_acct_note_skip(why: u32, horizon: u64) {
    STEP_ACCT.with(|a| a.borrow_mut().note_skip(why, horizon));
}
pub fn sift_rs_maint_acct_skip_of(outcome: u32) -> u32 {
    STEP_ACCT.with(|a| a.borrow().skip_of(outcome))
}
pub fn sift_rs_maint_acct_finalize_outcome(
    raw_outcome: u32,
    lock_yielded: bool,
    cap_yielded: bool,
) -> u32 {
    STEP_ACCT.with(|a| {
        a.borrow_mut()
            .finalize_outcome(raw_outcome, lock_yielded, cap_yielded)
    })
}
pub fn sift_rs_maint_acct_take_last_yielded() -> bool {
    STEP_ACCT.with(|a| a.borrow_mut().take_last_yielded())
}
#[derive(Debug)]
pub struct SiftRsMaintAcctSnapshotArgs {
    pub cur_wal: u64,
    pub phase_out: *mut u32,
    pub done_out: *mut u64,
    pub total_out: *mut u64,
    pub written_out: *mut u64,
    pub objects_out: *mut u64,
    pub wal_delta_out: *mut u64,
    pub aux_out: *mut c_int,
    pub horizon_out: *mut u64,
}
pub unsafe fn sift_rs_maint_acct_snapshot(
    SiftRsMaintAcctSnapshotArgs {
        cur_wal,
        phase_out,
        done_out,
        total_out,
        written_out,
        objects_out,
        wal_delta_out,
        aux_out,
        horizon_out,
    }: SiftRsMaintAcctSnapshotArgs,
) -> bool {
    STEP_ACCT.with(|cell| {
        let a = cell.borrow();
        unsafe {
            sift_pg_base::guard::write_opt(phase_out, a.phase);
            sift_pg_base::guard::write_opt(done_out, a.done);
            sift_pg_base::guard::write_opt(total_out, a.total);
            sift_pg_base::guard::write_opt(written_out, a.written);
            sift_pg_base::guard::write_opt(objects_out, a.objects);
            if !wal_delta_out.is_null() {
                *wal_delta_out = a.wal_delta(cur_wal);
            }
            sift_pg_base::guard::write_opt(aux_out, a.aux_workers);
            sift_pg_base::guard::write_opt(horizon_out, a.unsettled_horizon);
        }
        a.stepping
    })
}
pub fn sift_rs_maint_page_write_cost(
    pages: u64,
    needs_wal: bool,
    blcksz: u64,
    xlog_image: u64,
) -> u64 {
    page_write_cost(pages, needs_wal, blcksz, xlog_image)
}
pub fn sift_rs_maint_classify_unconnected(
    terminated: bool,
    db_valid: bool,
    sqlstate: c_int,
) -> u32 {
    classify_unconnected(terminated, db_valid, sqlstate) as u32
}
pub fn sift_rs_maint_blocker_slug(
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
pub fn sift_rs_maint_f1_backoff_ms(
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
pub fn sift_rs_maint_f1_retry_at(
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
pub fn sift_rs_maint_f1_in_backoff(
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
    let mut pol = StayLoopPolicy {
        look_ms: *look_ms_io,
        idle: *idle_io,
    };
    let res = pol.next_nap(worked, last_res, left_ms, yielded);
    {
        *look_ms_io = pol.look_ms;
        *idle_io = pol.idle;
        if let Some(nap) = res {
            *nap_out = nap;
            return true;
        }
    }
    false
}
#[derive(Debug)]
pub struct SiftRsMaintSwitchSegmentsArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub segs: *mut CSiftSegEntry,
    pub cur_len: c_int,
    pub max_segs: c_int,
    pub old_gens: &'a0 [u64],
    pub nold: c_int,
    pub neu: *const CSiftSegEntry,
    pub more: *const CSiftSegEntry,
    pub nmore: c_int,
    pub new_len_out: &'a1 mut c_int,
    pub insert_at_out: &'a2 mut c_int,
    pub ndocs_io: &'a3 mut u64,
    pub sum_dl_io: &'a4 mut u64,
}
pub unsafe fn sift_rs_maint_switch_segments(
    SiftRsMaintSwitchSegmentsArgs {
        segs,
        cur_len,
        max_segs,
        old_gens,
        nold,
        neu,
        more,
        nmore,
        new_len_out,
        insert_at_out,
        ndocs_io,
        sum_dl_io,
    }: SiftRsMaintSwitchSegmentsArgs<'_, '_, '_, '_, '_>,
) -> bool {
    unsafe {
        let cur_n = cur_len.max(0) as usize;
        let _old_n = nold.max(0) as usize;
        let more_n = nmore.max(0) as usize;
        let (cur, old) = (opt_slice(segs, cur_n), old_gens);
        let mut new_vec = Vec::with_capacity(usize::from(!neu.is_null()) + more_n);
        if !neu.is_null() {
            new_vec.push(*neu);
            if more_n > 0 {
                new_vec.extend_from_slice(opt_slice(more, more_n));
            }
        }
        let (out, outcome) = switch_segments(cur, old, &new_vec, max_segs.max(0) as usize);
        if !segs.is_null() && !out.is_empty() {
            sift_pg_base::guard::write_slice(segs, out.as_ref());
        }
        *ndocs_io = (*ndocs_io)
            .wrapping_sub(outcome.sub_ndocs)
            .wrapping_add(outcome.add_ndocs);
        *sum_dl_io = (*sum_dl_io)
            .wrapping_sub(outcome.sub_sum_dl)
            .wrapping_add(outcome.add_sum_dl);
        *new_len_out = outcome.new_len as i32;
        *insert_at_out = outcome.insert_at as i32;
        !outcome.overflow
    }
}
