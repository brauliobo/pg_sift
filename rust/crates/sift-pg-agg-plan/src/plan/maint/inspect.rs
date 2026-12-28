use crate::hooks::{host_lock as sift_maint_host_lock, host_unlock as sift_maint_host_unlock};
use core::ffi::{CStr, c_char, c_int};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use sift_maint::step_policy::{
    CapacityBlockerMessageArgs, RssTrimAction, capacity_blocker_message, decide_rss_trim,
    derived_trigger_name, format_rebuild_reasons, maint_pool_name, pacer_mode_name,
    worker_blocker_message,
};
use sift_maint::types::MaintMode;
use sift_pg_agg_abi::sys::shm_maint::{SIFT_MAINT_OUTCOMES, SIFT_SLOT_QUEUED};
use sift_pg_core::sys::runtime::maint::sched::{CMaintSlot, SIFT_MAINT_REL_BUCKETS};
pub const SIFT_MAINT_REL_OBS: usize = 512;
pub const SIFT_MAINT_HISTORY_SLOTS: usize = 256;
pub use crate::plan::consts::SIFT_MK_DERIVED_REFRESH_BYTE as SIFT_MK_DERIVED_REFRESH;
pub use sift_pg_base::abi::consts::SIFT_MEM_SOFT_PCT;
/// C-ABI mirror of `SiftMaintRelObs` (`src/core/maint/ffi.h`).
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
/// C-ABI mirror of `SiftMaintHistoryEntry` (`src/core/ffi.h`).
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
pub use sift_pg_base::abi::agg_types::CMaintDiag;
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
use crate::hooks::sift_maint_table;
use crate::hooks::{
    host_fill_progress as sift_maint_host_fill_progress, host_now as sift_maint_host_now,
    host_obs_view as sift_maint_host_obs_view,
    host_phase_visit_obs as sift_maint_host_phase_visit_obs,
    host_rel_am_id as sift_maint_host_rel_am_id, host_rss_log as sift_maint_host_rss_log,
    host_rss_sample as sift_maint_host_rss_sample, host_rss_trim as sift_maint_host_rss_trim,
};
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
unsafe fn obs_view(m: *mut sift_abi::HostMaintTable) -> CMaintObsView {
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
    unsafe { sift_maint_host_obs_view(m, &mut v) };
    v
}
#[inline]
unsafe fn ring_slot(counter: *mut u32, n: usize) -> usize {
    let atomic = unsafe { &*counter.cast::<AtomicU32>() };
    (atomic.fetch_add(1, Ordering::Relaxed) as usize) % n
}
fn rel_obs_find_locked(v: &CMaintObsView, db: u32, rel: u32, create: bool) -> *mut CMaintRelObs {
    unsafe {
        sift_maint_host_phase_visit_obs(0);
        let mut empty = -1isize;
        for i in 0..SIFT_MAINT_REL_OBS {
            let e = &*v.rel_obs.add(i);
            if e.db == db && e.rel == rel {
                return v.rel_obs.add(i);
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
            ring_slot(v.rel_obs_next, SIFT_MAINT_REL_OBS)
        };
        let dst = v.rel_obs.add(idx);
        ptr::write_bytes(dst, 0, 1);
        (*dst).db = db;
        (*dst).rel = rel;
        dst
    }
}
pub unsafe fn sift_maint_obs_read(
    m: *mut sift_abi::HostMaintTable,
    db: u32,
    rel: u32,
    out: *mut CMaintRelObs,
    next_run_at: &mut i64,
) -> bool {
    unsafe {
        sift_maint_host_phase_visit_obs(1);
        ptr::write_bytes(out, 0, 1);
        let v = obs_view(m);
        sift_maint_host_lock(m);
        let e = rel_obs_find_locked(&v, db, rel, false);
        let found = !e.is_null();
        if found {
            ptr::copy_nonoverlapping(e, out, 1);
        }
        let mut next = 0i64;
        let mut i = *v.rel_head.add(rel_bucket(db, rel));
        while i >= 0 {
            let s = &*v.slot.add(i as usize);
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
        sift_maint_host_unlock(m);
        *next_run_at = next;
        found
    }
}
pub fn sift_maint_rel_obs_note_run(
    db: u32,
    rel: u32,
    bytes_written: u64,
    elapsed_ms: u64,
    reused_batches: u64,
    rebuilt_batches: u64,
    trigger: u32,
) {
    unsafe {
        let m = sift_maint_table();
        if m.is_null() || db == 0 || rel == 0 {
            return;
        }
        let v = obs_view(m);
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
    let m = sift_maint_table();
    if m.is_null() {
        return;
    }
    unsafe {
        let v = obs_view(m);
        sift_maint_host_lock(m);
        let e = rel_obs_find_locked(&v, db, rel, true);
        f(&mut *e);
        sift_maint_host_unlock(m);
    }
}
pub fn sift_maint_rel_obs_note_trigger(db: u32, rel: u32, trigger: u32) {
    if trigger == 0 {
        return;
    }
    with_rel_obs_entry(db, rel, |e| {
        e.last_trigger = trigger as u8;
    });
}
pub fn sift_maint_rel_obs_note_preagg(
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
pub fn sift_maint_rel_obs_note_synced(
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
pub fn sift_maint_rel_obs_synced_ver(
    db: u32,
    rel: u32,
    index_relnum: u32,
    base_relnum: u32,
) -> u64 {
    if db == 0 || rel == 0 {
        return 0;
    }
    let m = sift_maint_table();
    if m.is_null() {
        return 0;
    }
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
    let a = unsafe { &*dst.cast::<AtomicU64>() };
    let mut cur = a.load(Ordering::Relaxed);
    while val > cur {
        match a.compare_exchange_weak(cur, val, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => break,
            Err(next) => cur = next,
        }
    }
}
pub unsafe extern "C" fn sift_maint_worker_rss_check(
    m: *mut sift_abi::HostMaintTable,
    report_out: *mut CRssReleaseReport,
) -> bool {
    unsafe {
        let (mut budget, mut rss_before, mut cache_bytes) = (0u64, 0u64, 0u64);
        let mut heap_free = 0u64;
        sift_maint_host_rss_sample(
            &mut budget,
            &mut rss_before,
            &mut cache_bytes,
            &mut heap_free,
        );
        let action = decide_rss_trim(
            budget,
            SIFT_MEM_SOFT_PCT,
            rss_before,
            cache_bytes,
            heap_free,
        );
        let trimmed = action != RssTrimAction::None;
        let rss_after = match action {
            RssTrimAction::FullTrim => sift_maint_host_rss_trim(true),
            RssTrimAction::HeapTrim => sift_maint_host_rss_trim(false),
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
        sift_pg_base::guard::write_opt(report_out, rep);
        trimmed
    }
}
#[derive(Debug)]
pub struct SiftMaintHistoryNoteStepArgs {
    pub db: u32,
    pub rel: u32,
    pub kind: u32,
    pub tier: u32,
    pub step: u32,
    pub trigger: u32,
    pub flags: u8,
    pub started_at: i64,
    pub bytes_written: i64,
    pub wal_bytes: i64,
    pub blocks_before: i64,
    pub blocks_after: i64,
    pub shrink_blocked: u16,
    pub sqlstate: u32,
}
pub fn sift_maint_history_note_step(
    SiftMaintHistoryNoteStepArgs {
        db,
        rel,
        kind,
        tier,
        step,
        trigger,
        flags,
        started_at,
        bytes_written,
        wal_bytes,
        blocks_before,
        blocks_after,
        shrink_blocked,
        sqlstate,
    }: SiftMaintHistoryNoteStepArgs,
) {
    unsafe {
        let m = sift_maint_table();
        if m.is_null() || db == 0 || rel == 0 {
            return;
        }
        let finished_at = sift_maint_host_now();
        let eff_start = if started_at != 0 {
            started_at
        } else {
            finished_at
        };
        let bb = blocks_before.max(0);
        let ba = blocks_after.max(0);
        let am = sift_maint_host_rel_am_id(rel);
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
        sift_maint_host_fill_progress(rel, &mut e);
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
pub unsafe fn sift_rs_maint_history_collect(
    m: *mut sift_abi::HostMaintTable,
    db: u32,
    filter_rel: u32,
    out_rows: *mut CMaintHistoryEntry,
) -> c_int {
    unsafe {
        if m.is_null() || out_rows.is_null() {
            return 0;
        }
        let v = obs_view(m);
        let mut n = 0usize;
        sift_maint_host_lock(m);
        for &e in sift_pg_base::guard::opt_slice(v.history, SIFT_MAINT_HISTORY_SLOTS) {
            if e.seq != 0 && e.db == db && (filter_rel == 0 || e.rel == filter_rel) {
                *out_rows.add(n) = e;
                n += 1;
            }
        }
        sift_maint_host_unlock(m);
        if n > 1 {
            let slice = core::slice::from_raw_parts_mut(out_rows, n);
            sift_host::sort::sort_unstable_by_key(&mut slice[..], |b| core::cmp::Reverse(b.seq));
        }
        n as i32
    }
}
pub unsafe fn sift_rs_maint_tally_summary(
    outcomes: *const u32,
    committed_out: &mut u64,
    idle_out: &mut u64,
    ended_out: &mut u64,
) {
    let s = unsafe { core::slice::from_raw_parts(outcomes, SIFT_MAINT_OUTCOMES) };
    let (committed, mut ended) = (u64::from(s[0]) + u64::from(s[1]), 0u64);
    for &c in s {
        ended += u64::from(c);
    }
    *committed_out = committed;
    *idle_out = ended.saturating_sub(committed);
    *ended_out = ended;
}
pub fn sift_rs_maint_derived_trigger_name(trigger: u32) -> *const c_char {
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
pub fn sift_rs_maint_pacer_mode_name(mode: u32) -> *const c_char {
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
pub fn sift_rs_maint_pool_name(pid: i32, live_pool: u8, tier: u32) -> *const c_char {
    const FAST: &CStr = c"fast";
    const HEAVY: &CStr = c"heavy";
    if maint_pool_name(pid, live_pool, tier) == "fast" {
        FAST.as_ptr()
    } else {
        HEAVY.as_ptr()
    }
}
pub fn sift_rs_maint_rebuild_reasons(mask: u16, buf: *mut c_char, buf_len: usize) -> usize {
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
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr().cast::<c_char>(), buf, copy_len);
        *buf.add(copy_len) = 0;
    }
    copy_len
}
type BlockerFmtFn = fn(CapacityBlockerMessageArgs) -> Option<String>;
fn format_diag_blocker(
    d: &CMaintDiag,
    in_recovery: bool,
    max_worker_processes: c_int,
    buf: *mut c_char,
    buf_len: usize,
    fmt: BlockerFmtFn,
) -> usize {
    let msg = fmt(CapacityBlockerMessageArgs {
        configured_max: d.configured_max,
        effective_max: d.effective_max,
        mode: mode_from_u32(d.mode),
        async_on: d.async_on,
        in_recovery,
        legacy_workers: d.legacy_workers,
        other_bgworkers: d.other_bgworkers,
        max_worker_processes,
    });
    write_opt_cstr(msg, buf, buf_len)
}
pub fn sift_rs_maint_capacity_blocker(
    diag: &CMaintDiag,
    in_recovery: bool,
    max_worker_processes: c_int,
    buf: *mut c_char,
    buf_len: usize,
) -> usize {
    format_diag_blocker(
        diag,
        in_recovery,
        max_worker_processes,
        buf,
        buf_len,
        capacity_blocker_message,
    )
}
pub fn sift_rs_maint_worker_blocker_fmt(
    diag: &CMaintDiag,
    in_recovery: bool,
    max_worker_processes: c_int,
    buf: *mut c_char,
    buf_len: usize,
) -> usize {
    format_diag_blocker(
        diag,
        in_recovery,
        max_worker_processes,
        buf,
        buf_len,
        worker_blocker_message,
    )
}
