use crate::hooks::{
    host_fill_progress, host_now, host_rel_am_id, host_rss_log, host_rss_sample, host_rss_trim, maint_counters,
    with_queue,
};
pub use crate::plan::consts::SIFT_MK_DERIVED_REFRESH_BYTE as SIFT_MK_DERIVED_REFRESH;
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use core::sync::atomic::Ordering;
pub use sift_maint::maint_inspect_abi_types::{CRssReleaseReport, SiftMaintHistoryNoteStepArgs};
use sift_maint::sched::observe::{CMaintHistoryEntry, CMaintRelObs};
use sift_maint::step_policy::{
    CapacityBlockerMessageArgs, RssTrimAction, capacity_blocker_message, decide_rss_trim, derived_trigger_name,
    format_rebuild_reasons, maint_pool_name, pacer_mode_name, worker_blocker_message,
};
use sift_maint::types::MaintMode;
pub use sift_pg_base::abi::agg_types::CMaintDiag;
pub use sift_pg_base::abi::consts::SIFT_MEM_SOFT_PCT;
pub fn sift_maint_rel_obs_note_run(
    db: u32,
    rel: u32,
    bytes_written: u64,
    elapsed_ms: u64,
    reused_batches: u64,
    rebuilt_batches: u64,
    trigger: u32,
) {
    with_rel_obs_entry(db, rel, |e| {
        e.runs = e.runs.wrapping_add(1);
        e.total_bytes_written = e.total_bytes_written.wrapping_add(bytes_written);
        e.last_bytes_written = bytes_written;
        e.total_ms = e.total_ms.wrapping_add(elapsed_ms);
        e.reused_batches = e.reused_batches.wrapping_add(reused_batches);
        e.rebuilt_batches = e.rebuilt_batches.wrapping_add(rebuilt_batches);
        if trigger != 0 {
            e.last_trigger = trigger as u8;
        }
    });
}
fn with_rel_obs_entry(db: u32, rel: u32, f: impl Fn(&mut CMaintRelObs)) {
    if db != 0 && rel != 0 {
        with_queue(&mut |queue| f(queue.rel_obs_mut(db, rel)));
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
pub fn sift_maint_rel_obs_note_preagg(db: u32, rel: u32, scans: u64, delta_rows: u64, fallbacks: u64) {
    with_rel_obs_entry(db, rel, |e| {
        e.preagg_scans = e.preagg_scans.wrapping_add(scans);
        e.delta_rows_overlaid = e.delta_rows_overlaid.wrapping_add(delta_rows);
        e.base_fallbacks = e.base_fallbacks.wrapping_add(fallbacks);
    });
}
pub fn sift_maint_rel_obs_note_synced(db: u32, rel: u32, index_relnum: u32, base_relnum: u32, synced_ver: u64) {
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
pub fn sift_maint_rel_obs_synced_ver(db: u32, rel: u32, index_relnum: u32, base_relnum: u32) -> u64 {
    let mut version = 0;
    if db != 0 && rel != 0 {
        with_queue(&mut |queue| {
            version = queue
                .rel_obs(db, rel)
                .filter(|e| e.synced_index_relnum == index_relnum && e.synced_base_relnum == base_relnum)
                .map_or(0, |e| e.synced_base_ver);
        });
    }
    version
}
/// Gives memory back to the system when this worker holds more than its budget, and counts it.
pub fn sift_maint_worker_rss_check() -> CRssReleaseReport {
    let [budget, before, cache_bytes, heap_free] = host_rss_sample();
    let action = decide_rss_trim(budget, SIFT_MEM_SOFT_PCT, before, cache_bytes, heap_free);
    let trimmed = action != RssTrimAction::None;
    let after = match action {
        RssTrimAction::FullTrim => host_rss_trim(true),
        RssTrimAction::HeapTrim => host_rss_trim(false),
        RssTrimAction::None => before,
    };
    let released = before.saturating_sub(after);
    if let Some(counters) = maint_counters() {
        let rss = &counters.rss;
        rss.checks.fetch_add(1, Ordering::Relaxed);
        rss.last_budget.store(budget, Ordering::Relaxed);
        rss.peak_bytes.fetch_max(before.max(after), Ordering::Relaxed);
        if trimmed {
            rss.trims.fetch_add(1, Ordering::Relaxed);
            rss.released_bytes.fetch_add(released, Ordering::Relaxed);
            rss.last_before.store(before, Ordering::Relaxed);
            rss.last_after.store(after, Ordering::Relaxed);
            host_rss_log(before, after, released, budget);
        }
    }
    CRssReleaseReport {
        rss_before_bytes: before,
        rss_after_bytes: after,
        released_bytes: released,
        budget_bytes: budget,
        trimmed,
        _pad: [0; 7],
    }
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
    if maint_counters().is_none() || db == 0 || rel == 0 {
        return;
    }
    let finished_at = host_now();
    let eff_start = if started_at != 0 { started_at } else { finished_at };
    let bb = blocks_before.max(0);
    let ba = blocks_after.max(0);
    let am = host_rel_am_id(rel);
    let mut e = CMaintHistoryEntry {
        seq: 0,
        db,
        rel,
        started_at: eff_start,
        finished_at,
        duration_ms: if finished_at > eff_start { (finished_at - eff_start) / 1000 } else { 0 },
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
    host_fill_progress(rel, &mut e);
    with_queue(&mut |queue| queue.note_step(e));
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
    if maint_pool_name(pid, live_pool, tier) == "fast" { FAST.as_ptr() } else { HEAVY.as_ptr() }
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
    let out = unsafe { sift_pg_base::guard::opt_slice_mut(buf.cast::<u8>(), buf_len) };
    sift_pg_base::cstr::write_cstr_buf(out, s.as_bytes())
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
pub fn sift_rs_maint_rebuild_reasons(mask: u16, buf: *mut c_char, buf_len: usize) -> usize {
    write_opt_cstr(format_rebuild_reasons(mask), buf, buf_len)
}
pub fn sift_rs_maint_capacity_blocker(
    diag: &CMaintDiag,
    in_recovery: bool,
    max_worker_processes: c_int,
    buf: *mut c_char,
    buf_len: usize,
) -> usize {
    format_diag_blocker(diag, in_recovery, max_worker_processes, buf, buf_len, capacity_blocker_message)
}
pub fn sift_rs_maint_worker_blocker_fmt(
    diag: &CMaintDiag,
    in_recovery: bool,
    max_worker_processes: c_int,
    buf: *mut c_char,
    buf_len: usize,
) -> usize {
    format_diag_blocker(diag, in_recovery, max_worker_processes, buf, buf_len, worker_blocker_message)
}
