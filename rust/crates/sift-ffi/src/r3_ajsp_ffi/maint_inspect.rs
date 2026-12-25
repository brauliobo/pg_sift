//! Live C-ABI cutover for `src/core/maint/inspect.c` (rel_obs, RSS trim policy,
//! maintenance history ring/sorting, queue tally math, and worker blocker formatting).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use sift_maint::r3_core::{
    RssTrimAction, capacity_blocker_message, decide_rss_trim, derived_trigger_name,
    format_rebuild_reasons, maint_pool_name, pacer_mode_name, worker_blocker_message,
};
use sift_maint::types::MaintMode;

use crate::core_runtime::maint_sched::{CMaintSlot, SIFT_MAINT_REL_BUCKETS};
use crate::tbc_rest_ffi::maint_types::{
    SIFT_MAINT_OUTCOMES, SIFT_SLOT_QUEUED, sift_maint_host_lock, sift_maint_host_unlock,
};

pub const SIFT_MAINT_REL_OBS: usize = 512;
pub const SIFT_MAINT_HISTORY_SLOTS: usize = 256;
pub const SIFT_MEM_SOFT_PCT: u64 = 80;
pub const SIFT_MK_DERIVED_REFRESH: u8 = 10;

/// C-ABI mirror of `SiftMaintRelObs` (`src/core/maint/sched.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintRelObs {
    pub db: u32,
    pub rel: u32,
    pub runs: u64,
    pub total_bytes_written: u64,
    pub last_bytes_written: u64,
    pub total_ms: u64,
    pub reused_batches: u64,
    pub rebuilt_batches: u64,
    pub preagg_scans: u64,
    pub delta_rows_overlaid: u64,
    pub base_fallbacks: u64,
    pub synced_base_ver: u64,
    pub synced_index_relnum: u32,
    pub synced_base_relnum: u32,
    pub last_trigger: u8,
    pub pad: [u8; 31],
}

const _: () = assert!(size_of::<CMaintRelObs>() == 128);

/// C-ABI mirror of `SiftMaintHistoryEntry` (`src/core/maint/history.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintHistoryEntry {
    pub seq: u64,
    pub db: u32,
    pub rel: u32,
    pub started_at: i64,
    pub finished_at: i64,
    pub duration_ms: i64,
    pub scanned_rows: i64,
    pub copied_rows: i64,
    pub carried_rows: i64,
    pub bytes_written: i64,
    pub wal_bytes: i64,
    pub blocks_before: i64,
    pub blocks_after: i64,
    pub blocks_shrunk: i64,
    pub sqlstate: u32,
    pub rebuild_reasons: u16,
    pub shrink_blocked: u16,
    pub kind: u8,
    pub tier: u8,
    pub step: u8,
    pub trigger: u8,
    pub am: u8,
    pub flags: u8,
    pub pad: [u8; 10],
}

const _: () = assert!(size_of::<CMaintHistoryEntry>() == 128);

/// C-ABI mirror of `SiftRssReleaseReport` (`src/core/memtrack.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CRssReleaseReport {
    pub rss_before_bytes: u64,
    pub rss_after_bytes: u64,
    pub released_bytes: u64,
    pub budget_bytes: u64,
    pub trimmed: bool,
    pub _pad: [u8; 7],
}

/// C-ABI mirror of `SiftMaintDiag` (`src/core/maint/sched_step.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintDiag {
    pub mode: u32,
    pub configured_max: c_int,
    pub effective_max: c_int,
    pub other_bgworkers: c_int,
    pub legacy_workers: c_int,
    pub async_on: bool,
    pub _pad: [u8; 3],
}

/// Pointers into `SiftMaintShmem` observability & history sections provided by C host.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMaintObsView {
    pub rel_obs: *mut CMaintRelObs,
    pub rel_obs_next: *mut u32,
    pub rel_head: *const i32,
    pub slot: *const CMaintSlot,
    pub history: *mut CMaintHistoryEntry,
    pub history_seq: *mut u64,
    pub history_next: *mut u32,
    pub rss_checks: *mut u64,
    pub rss_trim_count: *mut u64,
    pub rss_released_bytes: *mut u64,
    pub rss_peak_rss_bytes: *mut u64,
    pub rss_last_rss_before: *mut u64,
    pub rss_last_rss_after: *mut u64,
    pub rss_last_budget_bytes: *mut u64,
}

use crate::maint_pg_ffi::inspect_sql::{
    host_fill_progress as sift_maint_host_fill_progress, host_now as sift_maint_host_now,
    host_obs_view as sift_maint_host_obs_view,
    host_phase_visit_obs as sift_maint_host_phase_visit_obs,
    host_rel_am_id as sift_maint_host_rel_am_id, host_rss_log as sift_maint_host_rss_log,
    host_rss_sample as sift_maint_host_rss_sample, host_rss_trim as sift_maint_host_rss_trim,
};
use crate::maint_pg_ffi::runtime::sift_maint_table;

#[inline]
fn rel_bucket(db: u32, rel: u32) -> usize {
    let mut h = db.wrapping_mul(0x9e37_79b9) ^ rel;
    h ^= h >> 16;
    h = h.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 13;
    h = h.wrapping_mul(0xc2b2_ae35);
    h ^= h >> 16;
    (h as usize) & (SIFT_MAINT_REL_BUCKETS - 1)
}

#[inline]
unsafe fn obs_view(m: *mut c_void) -> CMaintObsView {
    let mut v = CMaintObsView {
        rel_obs: ptr::null_mut(),
        rel_obs_next: ptr::null_mut(),
        rel_head: ptr::null(),
        slot: ptr::null(),
        history: ptr::null_mut(),
        history_seq: ptr::null_mut(),
        history_next: ptr::null_mut(),
        rss_checks: ptr::null_mut(),
        rss_trim_count: ptr::null_mut(),
        rss_released_bytes: ptr::null_mut(),
        rss_peak_rss_bytes: ptr::null_mut(),
        rss_last_rss_before: ptr::null_mut(),
        rss_last_rss_after: ptr::null_mut(),
        rss_last_budget_bytes: ptr::null_mut(),
    };
    // SAFETY: `m` is a valid `SiftMaintShmem*` and `v` is writable.
    unsafe { sift_maint_host_obs_view(m, &mut v) };
    v
}

#[inline]
unsafe fn ring_slot(counter: *mut u32, n: usize) -> usize {
    // SAFETY: `counter` points to `SiftRing` (32-bit atomic counter in shared memory).
    let atomic = unsafe { &*counter.cast::<AtomicU32>() };
    (atomic.fetch_add(1, Ordering::Relaxed) as usize) % n
}

unsafe fn rel_obs_find_locked(
    v: &CMaintObsView,
    db: u32,
    rel: u32,
    create: bool,
) -> *mut CMaintRelObs {
    // SAFETY: C host updates the phase visit counter.
    unsafe { sift_maint_host_phase_visit_obs(0) };
    let mut empty: isize = -1;
    for i in 0..SIFT_MAINT_REL_OBS {
        // SAFETY: `v.rel_obs` has `SIFT_MAINT_REL_OBS` entries; caller holds `m->lock`.
        let e = unsafe { &*v.rel_obs.add(i) };
        if e.db == db && e.rel == rel {
            // SAFETY: `i < SIFT_MAINT_REL_OBS`.
            return unsafe { v.rel_obs.add(i) };
        }
        if empty < 0 && e.db == 0 {
            empty = i as isize;
        }
    }
    if !create {
        return ptr::null_mut();
    }
    let idx = if empty >= 0 {
        empty as usize
    } else {
        // SAFETY: `v.rel_obs_next` is a valid `SiftRing` counter.
        unsafe { ring_slot(v.rel_obs_next, SIFT_MAINT_REL_OBS) }
    };
    // SAFETY: `idx < SIFT_MAINT_REL_OBS` and caller holds `m->lock`.
    let dst = unsafe { v.rel_obs.add(idx) };
    // SAFETY: `dst` is uniquely accessible under `m->lock`.
    unsafe {
        ptr::write_bytes(dst, 0, 1);
        (*dst).db = db;
        (*dst).rel = rel;
    }
    dst
}

/// Reads observability counters and earliest delayed `not_before` (`sift_maint_obs_read`).
///
/// # Safety
/// `m` and `out` must be valid pointers; `next_run_at` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_obs_read(
    m: *mut c_void,
    db: u32,
    rel: u32,
    out: *mut CMaintRelObs,
    next_run_at: *mut i64,
) -> bool {
    // SAFETY: C host records the phase visit.
    unsafe { sift_maint_host_phase_visit_obs(1) };
    // SAFETY: `out` is writable for `sizeof(CMaintRelObs)`.
    unsafe { ptr::write_bytes(out, 0, 1) };
    // SAFETY: `m` is valid.
    let v = unsafe { obs_view(m) };
    // SAFETY: acquire exclusive lock matching C `sift_maint_obs_read`.
    unsafe { sift_maint_host_lock(m) };
    // SAFETY: lock held.
    let e = unsafe { rel_obs_find_locked(&v, db, rel, false) };
    let found = !e.is_null();
    if found {
        // SAFETY: `e` and `out` are valid non-overlapping pointers.
        unsafe { ptr::copy_nonoverlapping(e, out, 1) };
    }
    let mut next: i64 = 0;
    // SAFETY: bucket index is within `SIFT_MAINT_REL_BUCKETS`.
    let mut i = unsafe { *v.rel_head.add(rel_bucket(db, rel)) };
    while i >= 0 {
        // SAFETY: `i` is a valid slot index under `m->lock`.
        let s = unsafe { &*v.slot.add(i as usize) };
        if s.db == db
            && s.rel == rel
            && s.state == SIFT_SLOT_QUEUED
            && s.not_before > 0
            && (next == 0 || s.not_before < next)
        {
            next = s.not_before;
        }
        i = s.rel_next;
    }
    // SAFETY: release lock acquired above.
    unsafe { sift_maint_host_unlock(m) };
    if !next_run_at.is_null() {
        // SAFETY: `next_run_at` is writable.
        unsafe { *next_run_at = next };
    }
    found
}

/// Records a derived refresh run (`sift_maint_rel_obs_note_run`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_rel_obs_note_run(
    db: u32,
    rel: u32,
    bytes_written: u64,
    elapsed_ms: u64,
    reused_batches: u64,
    rebuilt_batches: u64,
    trigger: u32,
) {
    // SAFETY: `sift_maint_table()` returns null or a valid `SiftMaintShmem*`.
    let m = unsafe { sift_maint_table() };
    if m.is_null() || db == 0 || rel == 0 {
        return;
    }
    // SAFETY: `m` is non-null.
    let v = unsafe { obs_view(m) };
    // SAFETY: lock/unlock bracket protects `rel_obs`.
    unsafe {
        sift_maint_host_lock(m);
        let e = rel_obs_find_locked(&v, db, rel, true);
        (*e).runs = (*e).runs.wrapping_add(1);
        (*e).total_bytes_written = (*e).total_bytes_written.wrapping_add(bytes_written);
        (*e).last_bytes_written = bytes_written;
        (*e).total_ms = (*e).total_ms.wrapping_add(elapsed_ms);
        (*e).reused_batches = (*e).reused_batches.wrapping_add(reused_batches);
        (*e).rebuilt_batches = (*e).rebuilt_batches.wrapping_add(rebuilt_batches);
        if trigger != 0 {
            (*e).last_trigger = trigger as u8;
        }
        sift_maint_host_unlock(m);
    }
}

fn with_rel_obs_entry(db: u32, rel: u32, f: impl FnOnce(&mut CMaintRelObs)) {
    if db == 0 || rel == 0 {
        return;
    }
    // SAFETY: `sift_maint_table()` returns null or valid `SiftMaintShmem*`.
    let m = unsafe { sift_maint_table() };
    if m.is_null() {
        return;
    }
    // SAFETY: `m` is valid; lock protects `rel_obs`.
    unsafe {
        let v = obs_view(m);
        sift_maint_host_lock(m);
        let e = rel_obs_find_locked(&v, db, rel, true);
        f(&mut *e);
        sift_maint_host_unlock(m);
    }
}

/// Records the latest derived refresh trigger (`sift_maint_rel_obs_note_trigger`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_rel_obs_note_trigger(db: u32, rel: u32, trigger: u32) {
    if trigger == 0 {
        return;
    }
    with_rel_obs_entry(db, rel, |e| {
        e.last_trigger = trigger as u8;
    });
}

/// Records preagg scan observability counters (`sift_maint_rel_obs_note_preagg`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_rel_obs_note_preagg(
    db: u32,
    rel: u32,
    scans: u64,
    delta_rows: u64,
    fallbacks: u64,
) {
    with_rel_obs_entry(db, rel, |e| {
        e.preagg_scans = e.preagg_scans.wrapping_add(scans);
        e.delta_rows_overlaid = e.delta_rows_overlaid.wrapping_add(delta_rows);
        e.base_fallbacks = e.base_fallbacks.wrapping_add(fallbacks);
    });
}

/// Records latest synced base version (`sift_maint_rel_obs_note_synced`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_rel_obs_note_synced(
    db: u32,
    rel: u32,
    index_relnum: u32,
    base_relnum: u32,
    synced_ver: u64,
) {
    if synced_ver == 0 {
        return;
    }
    with_rel_obs_entry(db, rel, |e| {
        if e.synced_index_relnum != index_relnum
            || e.synced_base_relnum != base_relnum
            || synced_ver > e.synced_base_ver
        {
            e.synced_index_relnum = index_relnum;
            e.synced_base_relnum = base_relnum;
            e.synced_base_ver = synced_ver;
        }
    });
}

/// Reads latest synced base version (`sift_maint_rel_obs_synced_ver`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_rel_obs_synced_ver(
    db: u32,
    rel: u32,
    index_relnum: u32,
    base_relnum: u32,
) -> u64 {
    if db == 0 || rel == 0 {
        return 0;
    }
    // SAFETY: `sift_maint_table()` returns null or valid `SiftMaintShmem*`.
    let m = unsafe { sift_maint_table() };
    if m.is_null() {
        return 0;
    }
    // SAFETY: `m` is valid; lock protects `rel_obs`.
    unsafe {
        let v = obs_view(m);
        sift_maint_host_lock(m);
        let e = rel_obs_find_locked(&v, db, rel, false);
        let ver = if !e.is_null()
            && (*e).synced_index_relnum == index_relnum
            && (*e).synced_base_relnum == base_relnum
        {
            (*e).synced_base_ver
        } else {
            0
        };
        sift_maint_host_unlock(m);
        ver
    }
}

#[inline]
unsafe fn atomic_max_u64(dst: *mut u64, val: u64) {
    // SAFETY: `dst` points to a `pg_atomic_uint64` in shared memory.
    let a = unsafe { &*dst.cast::<AtomicU64>() };
    let mut cur = a.load(Ordering::Relaxed);
    while val > cur {
        match a.compare_exchange_weak(cur, val, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => break,
            Err(next) => cur = next,
        }
    }
}

/// Evaluates maintenance worker RSS pressure, triggers cache/OS trim, and updates shmem telemetry.
///
/// # Safety
/// `m` and `report_out` may be null; if non-null they must point to valid `SiftMaintShmem`
/// and `SiftRssReleaseReport` respectively.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_worker_rss_check(
    m: *mut c_void,
    report_out: *mut CRssReleaseReport,
) -> bool {
    let mut budget: u64 = 0;
    let mut rss_before: u64 = 0;
    let mut cache_bytes: u64 = 0;
    let mut heap_free: u64 = 0;
    // SAFETY: all out pointers are valid stack locals.
    unsafe {
        sift_maint_host_rss_sample(
            &mut budget,
            &mut rss_before,
            &mut cache_bytes,
            &mut heap_free,
        )
    };
    let action = decide_rss_trim(
        budget,
        SIFT_MEM_SOFT_PCT,
        rss_before,
        cache_bytes,
        heap_free,
    );
    let trimmed = action != RssTrimAction::None;
    let rss_after = match action {
        RssTrimAction::FullTrim => {
            // SAFETY: host discards caches, trims OS heap, and re-reads RssAnon.
            unsafe { sift_maint_host_rss_trim(true) }
        }
        RssTrimAction::HeapTrim => {
            // SAFETY: host trims OS heap and re-reads RssAnon.
            unsafe { sift_maint_host_rss_trim(false) }
        }
        RssTrimAction::None => rss_before,
    };
    let rep = CRssReleaseReport {
        rss_before_bytes: rss_before,
        rss_after_bytes: rss_after,
        released_bytes: rss_before.saturating_sub(rss_after),
        budget_bytes: budget,
        trimmed,
        _pad: [0; 7],
    };
    if !m.is_null() {
        // SAFETY: `m` is a valid `SiftMaintShmem*` and atomic counters are 8-byte aligned.
        unsafe {
            let v = obs_view(m);
            (&*v.rss_checks.cast::<AtomicU64>()).fetch_add(1, Ordering::Relaxed);
            (&*v.rss_last_budget_bytes.cast::<AtomicU64>())
                .store(rep.budget_bytes, Ordering::Relaxed);
            atomic_max_u64(
                v.rss_peak_rss_bytes,
                rep.rss_before_bytes.max(rep.rss_after_bytes),
            );
            if trimmed {
                (&*v.rss_trim_count.cast::<AtomicU64>()).fetch_add(1, Ordering::Relaxed);
                (&*v.rss_released_bytes.cast::<AtomicU64>())
                    .fetch_add(rep.released_bytes, Ordering::Relaxed);
                (&*v.rss_last_rss_before.cast::<AtomicU64>())
                    .store(rep.rss_before_bytes, Ordering::Relaxed);
                (&*v.rss_last_rss_after.cast::<AtomicU64>())
                    .store(rep.rss_after_bytes, Ordering::Relaxed);
                sift_maint_host_rss_log(
                    rep.rss_before_bytes,
                    rep.rss_after_bytes,
                    rep.released_bytes,
                    rep.budget_bytes,
                );
            }
        }
    }
    if !report_out.is_null() {
        // SAFETY: `report_out` is writable.
        unsafe { *report_out = rep };
    }
    trimmed
}

/// Appends one completed maintenance step into the shared history ring (`sift_maint_history_note_step`).
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn sift_maint_history_note_step(
    db: u32,
    rel: u32,
    kind: u32,
    tier: u32,
    step: u32,
    trigger: u32,
    flags: u8,
    started_at: i64,
    bytes_written: i64,
    wal_bytes: i64,
    blocks_before: i64,
    blocks_after: i64,
    shrink_blocked: u16,
    sqlstate: u32,
) {
    // SAFETY: `sift_maint_table()` returns null or a valid `SiftMaintShmem*`.
    let m = unsafe { sift_maint_table() };
    if m.is_null() || db == 0 || rel == 0 {
        return;
    }
    // SAFETY: `sift_maint_host_now()` wraps `GetCurrentTimestamp()`.
    let finished_at = unsafe { sift_maint_host_now() };
    let eff_start = if started_at != 0 {
        started_at
    } else {
        finished_at
    };
    let bb = blocks_before.max(0);
    let ba = blocks_after.max(0);
    // SAFETY: `sift_maint_host_rel_am_id` safely queries AM id when in transaction.
    let am = unsafe { sift_maint_host_rel_am_id(rel) };
    let mut e = CMaintHistoryEntry {
        seq: 0,
        db,
        rel,
        started_at: eff_start,
        finished_at,
        duration_ms: if finished_at > eff_start {
            (finished_at - eff_start) / 1000
        } else {
            0
        },
        scanned_rows: 0,
        copied_rows: 0,
        carried_rows: 0,
        bytes_written: bytes_written.max(0),
        wal_bytes: wal_bytes.max(0),
        blocks_before: bb,
        blocks_after: ba,
        blocks_shrunk: bb.saturating_sub(ba),
        sqlstate,
        rebuild_reasons: 0,
        shrink_blocked,
        kind: kind as u8,
        tier: tier as u8,
        step: step as u8,
        trigger: trigger as u8,
        am,
        flags,
        pad: [0; 10],
    };
    // SAFETY: host fills progress fields from `sift_progress_last()`.
    unsafe { sift_maint_host_fill_progress(rel, &mut e) };
    // SAFETY: `m` is valid; lock protects `rel_obs` and `history`.
    unsafe {
        let v = obs_view(m);
        sift_maint_host_lock(m);
        if e.kind == SIFT_MK_DERIVED_REFRESH && (e.trigger == 0 || e.bytes_written == 0) {
            let obs = rel_obs_find_locked(&v, db, rel, false);
            if !obs.is_null() {
                if e.trigger == 0 {
                    e.trigger = (*obs).last_trigger;
                }
                if e.bytes_written == 0 {
                    e.bytes_written = (*obs).last_bytes_written as i64;
                }
            }
        }
        *v.history_seq = (*v.history_seq).wrapping_add(1);
        e.seq = *v.history_seq;
        let idx = ring_slot(v.history_next, SIFT_MAINT_HISTORY_SLOTS);
        *v.history.add(idx) = e;
        sift_maint_host_unlock(m);
    }
}

/// Snapshots and descending-seq sorts history rows for `db` (and optional `filter_rel`).
///
/// # Safety
/// `m` and `out_rows` (capacity `SIFT_MAINT_HISTORY_SLOTS`) must be valid pointers.
pub(crate) unsafe fn sift_rs_maint_history_collect(
    m: *mut c_void,
    db: u32,
    filter_rel: u32,
    out_rows: *mut CMaintHistoryEntry,
) -> c_int {
    if m.is_null() || out_rows.is_null() {
        return 0;
    }
    // SAFETY: `m` is valid; lock protects `history`.
    let v = unsafe { obs_view(m) };
    let mut n = 0usize;
    // SAFETY: lock protects `v.history[0..SIFT_MAINT_HISTORY_SLOTS]`.
    unsafe {
        sift_maint_host_lock(m);
        for i in 0..SIFT_MAINT_HISTORY_SLOTS {
            let e = *v.history.add(i);
            if e.seq != 0 && e.db == db && (filter_rel == 0 || e.rel == filter_rel) {
                *out_rows.add(n) = e;
                n += 1;
            }
        }
        sift_maint_host_unlock(m);
    }
    if n > 1 {
        // SAFETY: `out_rows[0..n]` is initialized and exclusively owned by caller.
        let slice = unsafe { core::slice::from_raw_parts_mut(out_rows, n) };
        slice.sort_unstable_by_key(|b| core::cmp::Reverse(b.seq));
    }
    n as c_int
}

/// Computes `(committed_steps, idle_steps, ended_steps)` from a `SiftMaintTally.outcome` array.
///
/// # Safety
/// `outcomes` must point to `SIFT_MAINT_OUTCOMES` `u32` elements; out pointers must be valid.
pub(crate) unsafe fn sift_rs_maint_tally_summary(
    outcomes: *const u32,
    committed_out: *mut u64,
    idle_out: *mut u64,
    ended_out: *mut u64,
) {
    // SAFETY: caller provides `SIFT_MAINT_OUTCOMES` entries.
    let s = unsafe { core::slice::from_raw_parts(outcomes, SIFT_MAINT_OUTCOMES) };
    let committed = u64::from(s[0]) + u64::from(s[1]);
    let mut ended = 0u64;
    for &c in s {
        ended += u64::from(c);
    }
    // SAFETY: out pointers are valid.
    unsafe {
        *committed_out = committed;
        *idle_out = ended.saturating_sub(committed);
        *ended_out = ended;
    }
}

/// Returns the static C string for `SiftDerivedTrigger`, or null for `NONE`.
pub(crate) fn sift_rs_maint_derived_trigger_name(trigger: u32) -> *const c_char {
    const BASE_DV: &CStr = c"base_dv";
    const BASE_L0: &CStr = c"base_l0";
    const LOOKUP_JOURNAL: &CStr = c"lookup_journal";
    const SCOPE_PAIRS: &CStr = c"scope_pairs";
    const MANUAL: &CStr = c"manual";
    match derived_trigger_name(trigger as u8) {
        Some("base_dv") => BASE_DV.as_ptr(),
        Some("base_l0") => BASE_L0.as_ptr(),
        Some("lookup_journal") => LOOKUP_JOURNAL.as_ptr(),
        Some("scope_pairs") => SCOPE_PAIRS.as_ptr(),
        Some("manual") => MANUAL.as_ptr(),
        _ => ptr::null(),
    }
}

/// Returns the static C string for `SiftPacerMode`.
pub(crate) fn sift_rs_maint_pacer_mode_name(mode: u32) -> *const c_char {
    const FULL: &CStr = c"full";
    const MODERATE: &CStr = c"moderate";
    const THROTTLED: &CStr = c"throttled";
    const DEFERRED: &CStr = c"deferred";
    match pacer_mode_name(mode) {
        "moderate" => MODERATE.as_ptr(),
        "throttled" => THROTTLED.as_ptr(),
        "deferred" => DEFERRED.as_ptr(),
        _ => FULL.as_ptr(),
    }
}

/// Returns `"fast"` or `"heavy"` for queue pool display.
pub(crate) fn sift_rs_maint_pool_name(pid: i32, live_pool: u8, tier: u32) -> *const c_char {
    const FAST: &CStr = c"fast";
    const HEAVY: &CStr = c"heavy";
    if maint_pool_name(pid, live_pool, tier) == "fast" {
        FAST.as_ptr()
    } else {
        HEAVY.as_ptr()
    }
}

/// Writes formatted rebuild reasons into `buf[0..buf_len]` (NUL-terminated). Returns length written (0 if empty).
///
/// # Safety
/// `buf` must be writable for `buf_len` bytes when `buf_len > 0`.
pub(crate) unsafe fn sift_rs_maint_rebuild_reasons(
    mask: u16,
    buf: *mut c_char,
    buf_len: usize,
) -> usize {
    write_opt_cstr(format_rebuild_reasons(mask), buf, buf_len)
}

fn mode_from_u32(v: u32) -> MaintMode {
    match v {
        1 => MaintMode::Local,
        2 => MaintMode::Dynamic,
        3 => MaintMode::Launcher,
        _ => MaintMode::Off,
    }
}

fn write_opt_cstr(msg: Option<String>, buf: *mut c_char, buf_len: usize) -> usize {
    let Some(s) = msg else {
        return 0;
    };
    if buf.is_null() || buf_len == 0 {
        return 0;
    }
    let bytes = s.as_bytes();
    let copy_len = bytes.len().min(buf_len - 1);
    // SAFETY: caller guarantees `buf` is writable for `buf_len` bytes.
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr().cast::<c_char>(), buf, copy_len);
        *buf.add(copy_len) = 0;
    }
    copy_len
}

type BlockerFmtFn = fn(c_int, c_int, MaintMode, bool, bool, c_int, c_int, c_int) -> Option<String>;

unsafe fn format_diag_blocker(
    diag: *const CMaintDiag,
    in_recovery: bool,
    max_worker_processes: c_int,
    buf: *mut c_char,
    buf_len: usize,
    fmt: BlockerFmtFn,
) -> usize {
    // SAFETY: `diag` is valid.
    let d = unsafe { &*diag };
    let msg = fmt(
        d.configured_max,
        d.effective_max,
        mode_from_u32(d.mode),
        d.async_on,
        in_recovery,
        d.legacy_workers,
        d.other_bgworkers,
        max_worker_processes,
    );
    write_opt_cstr(msg, buf, buf_len)
}

/// Formats `capacity_blocker(diag)` into `buf[0..buf_len]`. Returns length (> 0 if blocked).
///
/// # Safety
/// `diag` must be valid; `buf` must be writable for `buf_len` bytes.
pub(crate) unsafe fn sift_rs_maint_capacity_blocker(
    diag: *const CMaintDiag,
    in_recovery: bool,
    max_worker_processes: c_int,
    buf: *mut c_char,
    buf_len: usize,
) -> usize {
    // SAFETY: `diag` and `buf` satisfy caller invariants.
    unsafe {
        format_diag_blocker(
            diag,
            in_recovery,
            max_worker_processes,
            buf,
            buf_len,
            capacity_blocker_message,
        )
    }
}

/// Formats `sift_maint_worker_blocker(diag)` into `buf[0..buf_len]`. Returns length (> 0 if blocked).
///
/// # Safety
/// `diag` must be valid; `buf` must be writable for `buf_len` bytes.
pub(crate) unsafe fn sift_rs_maint_worker_blocker_fmt(
    diag: *const CMaintDiag,
    in_recovery: bool,
    max_worker_processes: c_int,
    buf: *mut c_char,
    buf_len: usize,
) -> usize {
    // SAFETY: `diag` and `buf` satisfy caller invariants.
    unsafe {
        format_diag_blocker(
            diag,
            in_recovery,
            max_worker_processes,
            buf,
            buf_len,
            worker_blocker_message,
        )
    }
}
