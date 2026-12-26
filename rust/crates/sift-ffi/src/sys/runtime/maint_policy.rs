//! C-ABI FFI exports for `sift-maint` policies:
//! - Standby horizon 8-slot seqlock ring & wraparound check (`pace.c` -> `sift_maint::horizon`)
//! - Unified WAL token-bucket & page pacing deadline (`pace.c` -> `sift_maint::wal_budget`)
//! - Physical standby WAL sender evaluation (`standby.c` -> `sift_maint::standby`)
//! - VACUUM rewrite cap/budget & parallel space deferral (`vacuum.c`/`vacuum_owed.c` -> `sift_maint::vacuum_policy`)
//! - Crash-loop marker/counter file tracking & quarantine escalation (`crash.c` -> `sift_maint::crash`)

use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use core::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use sift_maint::crash::CRASH_LIMIT;
use sift_maint::horizon::{
    HORIZON_RING_SLOTS, HORIZON_SAMPLE_SECS, STANDBY_SAFE_LAG_SECS, wraparound_urgent,
};
use sift_maint::standby::{
    ReplicationKind, WalSenderSample, WalSenderState, blocks_tail, evaluate_senders,
};
use sift_maint::step_fsm::kind_backoff_us;
use sift_maint::vacuum_policy::{
    VacuumPolicyAction, VacuumRewritePolicy, rewrite_budget, rewrite_cap,
};
use sift_maint::wal_budget::{WalRateBucket, f2_step_budget, pace_deadline_us, pace_units};

use crate::sys::runtime::maint_sched::maint_kind_from_u8;

const SAMPLE_INTERVAL_US: i64 = HORIZON_SAMPLE_SECS * 1_000_000;
const SAFE_LAG_US: i64 = STANDBY_SAFE_LAG_SECS * 1_000_000;

// ============================================================================
// 1. Standby Horizon Ring (`src/core/maint/pace.h`)
// ============================================================================

#[repr(C)]
#[derive(Debug)]
pub struct CHorizonSample {
    pub ts: AtomicI64,
    pub horizon: AtomicU64,
}

#[repr(C)]
#[derive(Debug)]
pub struct CStandbyHorizon {
    pub version: AtomicU32,
    pub head: AtomicU32,
    pub slot: [CHorizonSample; HORIZON_RING_SLOTS],
}

/// # Safety
/// `r` must point to a valid writable `SiftStandbyHorizon`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_horizon_ring_init(r: *mut CStandbyHorizon) {
    if r.is_null() {
        return;
    }
    // SAFETY: caller guarantees `r` points to 136 writable bytes.
    unsafe { ptr::write_bytes(r, 0, 1) };
}

/// # Safety
/// `r` must point to a valid `SiftStandbyHorizon` in SHM or backend memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_horizon_ring_record(
    r: *mut CStandbyHorizon,
    now: i64,
    raw: u64,
) -> bool {
    if r.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `r` is valid and properly aligned.
    let ring = unsafe { &*r };
    let v = ring.version.load(Ordering::Acquire);
    if (v & 1) != 0
        || ring
            .version
            .compare_exchange(v, v.wrapping_add(1), Ordering::Acquire, Ordering::Relaxed)
            .is_err()
    {
        return false;
    }
    let head = ring.head.load(Ordering::Acquire);
    if head > 0 {
        let prev = ((head - 1) as usize) % HORIZON_RING_SLOTS;
        let prev_ts = ring.slot[prev].ts.load(Ordering::Acquire);
        if now.saturating_sub(prev_ts) < SAMPLE_INTERVAL_US {
            ring.version.store(v, Ordering::Release);
            return false;
        }
    }
    let idx = (head as usize) % HORIZON_RING_SLOTS;
    ring.slot[idx].ts.store(now, Ordering::Release);
    ring.slot[idx].horizon.store(raw, Ordering::Release);
    ring.head.store(head.wrapping_add(1), Ordering::Release);
    ring.version.store(v.wrapping_add(2), Ordering::Release);
    true
}

/// Read lagged horizon from seqlock ring (`sift_horizon_ring_lagged`).
///
/// # Safety
/// `r` must point to a valid `SiftStandbyHorizon`.
pub unsafe fn sift_rs_horizon_ring_lagged(r: *const CStandbyHorizon, now: i64, raw: u64) -> u64 {
    if r.is_null() {
        return raw;
    }
    // SAFETY: caller guarantees `r` is valid.
    let ring = unsafe { &*r };
    let mut copy = [(0i64, 0u64); HORIZON_RING_SLOTS];
    let mut ok = false;
    for _ in 0..1000 {
        let v = ring.version.load(Ordering::Acquire);
        if (v & 1) != 0 {
            continue;
        }
        let _ = ring.head.load(Ordering::Acquire);
        for (i, dst) in copy.iter_mut().enumerate() {
            dst.0 = ring.slot[i].ts.load(Ordering::Acquire);
            dst.1 = ring.slot[i].horizon.load(Ordering::Acquire);
        }
        if ring.version.load(Ordering::Relaxed) == v {
            ok = true;
            break;
        }
    }
    if !ok {
        return raw;
    }
    let mut best: Option<(i64, u64)> = None;
    let mut oldest: Option<(i64, u64)> = None;
    for (ts, h) in copy {
        if ts == 0 {
            continue;
        }
        if oldest.is_none_or(|(ots, _)| ts < ots) {
            oldest = Some((ts, h));
        }
        if now.saturating_sub(ts) >= SAFE_LAG_US && best.is_none_or(|(bts, _)| ts > bts) {
            best = Some((ts, h));
        }
    }
    let Some((_, h)) = best.or(oldest) else {
        return raw;
    };
    h.min(raw)
}

pub fn sift_rs_horizon_wraparound_urgent(
    next_xid: u32,
    oldest_xid: u32,
    freeze_max_age: i32,
) -> bool {
    wraparound_urgent(next_xid, oldest_xid, freeze_max_age.max(0) as u32)
}

// ============================================================================
// 2. WAL Rate Bucket & Page Pacing (`src/core/maint/pace.h`)
// ============================================================================

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_pace_deadline_us(
    now_us: u64,
    wal_due_us: u64,
    units: u32,
    delay_ms: c_int,
) -> u64 {
    pace_deadline_us(now_us, wal_due_us, units, delay_ms)
}

/// # Safety
/// `acc` must point to a valid writable `u64`.
pub unsafe fn sift_rs_f2_pace_units(acc: *mut u64, npages: u64) -> u32 {
    if acc.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `acc` is valid.
    unsafe { pace_units(&mut *acc, npages) }
}

pub fn sift_rs_f2_step_budget(sync_standby_active: bool) -> u64 {
    f2_step_budget(sync_standby_active)
}

/// Lock-free CAS reservation on a DSM `pg_atomic_uint64` WAL token bucket.
///
/// # Safety
/// `bucket` must point to a valid aligned DSM `u64` atomic.
pub unsafe fn sift_rs_wal_reserve(bucket: *mut u64, now_us: u64, bytes: u64, kbps: i32) -> u64 {
    if bucket.is_null() {
        return now_us;
    }
    // SAFETY: caller guarantees `bucket` is a valid aligned DSM `pg_atomic_uint64`.
    let atom = unsafe { &*bucket.cast::<AtomicU64>() };
    WalRateBucket::reserve_atomic(atom, now_us, bytes, kbps)
}

// ============================================================================
// 3. Physical Standby WAL Sender Evaluation (`src/core/maint/standby.c`)
// ============================================================================

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CWalSenderSample {
    pub pid: i32,
    pub is_physical: bool,
    pub is_catchup_or_streaming: bool,
    pub sync_priority: i32,
    pub apply_lsn: u64,
    pub write_lsn: u64,
    pub flush_lsn: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CStandbyResult {
    pub found: bool,
    pub blocks_tail: bool,
    pub max_lag_bytes: u64,
    pub replay_floor_lsn: u64,
}

/// Evaluate physical standby senders using `sift_maint::standby::{evaluate_senders, blocks_tail}`.
///
/// # Safety
/// `samples` must hold `n` elements when `n > 0`; `out` must be writable.
pub unsafe fn sift_rs_standby_evaluate(
    insert_lsn: u64,
    samples: *const CWalSenderSample,
    n: u32,
    sync_only: bool,
    standby_conflicts: bool,
    out: *mut CStandbyResult,
) {
    if out.is_null() {
        return;
    }
    let raw: &[CWalSenderSample] = {
        // SAFETY: caller guarantees `samples` has `n` valid entries.
        unsafe { crate::guard::opt_slice(samples, n as usize) }
    };
    let converted: Vec<WalSenderSample> = raw
        .iter()
        .map(|s| WalSenderSample {
            pid: s.pid,
            kind: if s.is_physical {
                ReplicationKind::Physical
            } else {
                ReplicationKind::Logical
            },
            state: if s.is_catchup_or_streaming {
                WalSenderState::Streaming
            } else {
                WalSenderState::Startup
            },
            sync_priority: s.sync_priority,
            apply_lsn: s.apply_lsn,
            write_lsn: s.write_lsn,
            flush_lsn: s.flush_lsn,
        })
        .collect();
    let status = evaluate_senders(insert_lsn, &converted, sync_only);
    // SAFETY: `out` validated non-null.
    unsafe {
        *out = CStandbyResult {
            found: status.active_replaying > 0,
            blocks_tail: blocks_tail(standby_conflicts, status),
            max_lag_bytes: status.max_lag_bytes,
            replay_floor_lsn: status.replay_floor_lsn,
        };
    }
}

// ============================================================================
// 4. VACUUM Rewrite & Parallel Deferral Policy (`vacuum.c` / `vacuum_owed.c`)
// ============================================================================

pub fn sift_rs_vacuum_rewrite_cap(limit_mb: i32) -> u64 {
    rewrite_cap(limit_mb.max(0) as u32)
}

pub fn sift_rs_vacuum_rewrite_budget(limit_mb: i32, aggressive: bool, is_autovacuum: bool) -> u64 {
    rewrite_budget(limit_mb.max(0) as u32, aggressive, is_autovacuum)
}

pub fn sift_rs_vacuum_parallel_defer(in_parallel_mode: bool, has_active_snapshot: bool) -> bool {
    matches!(
        VacuumRewritePolicy::check_parallel_space_step(in_parallel_mode, has_active_snapshot),
        VacuumPolicyAction::DeferToPreCommit
    )
}

// ============================================================================
// 5. Crash Marker / Counter Persistence & Escalation (`src/core/maint/crash.c`)
// ============================================================================

const CRASH_SUBDIR: &str = "pg_sift/maint_crash";

/// Outcome for one reaped leftover crash marker.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CCrashReapEvent {
    pub db: u32,
    pub rel: u32,
    pub kind: u8,
    pub escalate: bool,
    pub crashes: u32,
    pub backoff_us: i64,
}

fn cstr_path(p: *const c_char) -> Option<PathBuf> {
    if p.is_null() {
        return None;
    }
    // SAFETY: caller passes a valid NUL-terminated `DataDir` path.
    let s = unsafe { CStr::from_ptr(p) }.to_str().ok()?;
    Some(PathBuf::from(s))
}

fn write_err_msg(dst: *mut c_char, cap: usize, msg: &str) {
    if dst.is_null() || cap == 0 {
        return;
    }
    let bytes = msg.as_bytes();
    let n = bytes.len().min(cap - 1);
    // SAFETY: `dst` points to `cap` writable bytes.
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), dst.cast::<u8>(), n);
        *dst.add(n) = 0;
    }
}

fn ensure_crash_dir(data_dir: &Path) -> Result<PathBuf, String> {
    let pg_sift = data_dir.join("pg_sift");
    fs::create_dir_all(&pg_sift).map_err(|e| {
        format!(
            "sift: could not create directory \"{}\": {e}",
            pg_sift.display()
        )
    })?;
    let dir = data_dir.join(CRASH_SUBDIR);
    fs::create_dir_all(&dir).map_err(|e| {
        format!(
            "sift: could not create directory \"{}\": {e}",
            dir.display()
        )
    })?;
    Ok(dir)
}

fn write_atomic(path: &Path, content: &str, pid: i32, label: &str) -> Result<(), String> {
    let tmp = PathBuf::from(format!("{}.tmp.{pid}", path.display()));
    let mut f = fs::File::create(&tmp)
        .map_err(|e| format!("sift: could not create {label} \"{}\": {e}", tmp.display()))?;
    if let Err(e) = f.write_all(content.as_bytes()) {
        let _ = fs::remove_file(&tmp);
        return Err(format!(
            "sift: could not write {label} \"{}\": {e}",
            tmp.display()
        ));
    }
    drop(f);
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!(
            "sift: could not rename {label} \"{}\" to \"{}\": {e}",
            tmp.display(),
            path.display()
        ));
    }
    Ok(())
}

fn unlink_ignore_enoent(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!(
            "sift: could not remove file \"{}\": {e}",
            path.display()
        )),
    }
}

fn read_crash_count(dir: &Path, db: u32, rel: u32, kind: u8) -> Result<u32, (i32, String)> {
    let path = dir.join(format!("cnt_{db}_{rel}_{kind}"));
    let raw = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => {
            return Err((
                1,
                format!(
                    "sift: could not read crash counter \"{}\": {e}",
                    path.display()
                ),
            ));
        }
    };
    raw.split_whitespace()
        .next()
        .and_then(|tok| tok.parse::<u32>().ok())
        .ok_or_else(|| {
            (
                2,
                format!("sift: malformed crash counter \"{}\"", path.display()),
            )
        })
}

/// Write `run_<worker>` atomically. Returns `0` on OK, `1` on I/O error.
///
/// # Safety
/// `data_dir` is NUL-terminated; `err_buf` has `err_cap` writable bytes.
pub unsafe fn sift_rs_crash_begin(
    data_dir: *const c_char,
    worker: i32,
    db: u32,
    rel: u32,
    kind: u8,
    pid: i32,
    err_buf: *mut c_char,
    err_cap: usize,
) -> i32 {
    let Some(base) = cstr_path(data_dir) else {
        return 1;
    };
    let dir = match ensure_crash_dir(&base) {
        Ok(d) => d,
        Err(msg) => {
            write_err_msg(err_buf, err_cap, &msg);
            return 1;
        }
    };
    let path = dir.join(format!("run_{worker}"));
    let line = format!("{db} {rel} {kind} {pid}\n");
    if let Err(msg) = write_atomic(&path, &line, pid, "crash marker") {
        write_err_msg(err_buf, err_cap, &msg);
        return 1;
    }
    0
}

/// Remove `run_<worker>` (ignoring ENOENT). Returns `0` on OK, `1` on I/O error.
///
/// # Safety
/// `data_dir` is NUL-terminated; `err_buf` has `err_cap` writable bytes.
pub unsafe fn sift_rs_crash_end(
    data_dir: *const c_char,
    worker: i32,
    err_buf: *mut c_char,
    err_cap: usize,
) -> i32 {
    let Some(base) = cstr_path(data_dir) else {
        return 1;
    };
    let path = base.join(CRASH_SUBDIR).join(format!("run_{worker}"));
    if let Err(msg) = unlink_ignore_enoent(&path) {
        write_err_msg(err_buf, err_cap, &msg);
        return 1;
    }
    0
}

/// Remove `cnt_<db>_<rel>_<kind>` (ignoring ENOENT). Returns `0` on OK, `1` on I/O error.
///
/// # Safety
/// `data_dir` is NUL-terminated; `err_buf` has `err_cap` writable bytes.
pub unsafe fn sift_rs_crash_count_delete(
    data_dir: *const c_char,
    db: u32,
    rel: u32,
    kind: u8,
    err_buf: *mut c_char,
    err_cap: usize,
) -> i32 {
    let Some(base) = cstr_path(data_dir) else {
        return 1;
    };
    let path = base
        .join(CRASH_SUBDIR)
        .join(format!("cnt_{db}_{rel}_{kind}"));
    if let Err(msg) = unlink_ignore_enoent(&path) {
        write_err_msg(err_buf, err_cap, &msg);
        return 1;
    }
    0
}

fn open_crash_dir(
    data_dir: *const c_char,
    err_buf: *mut c_char,
    err_cap: usize,
) -> Result<Option<(PathBuf, fs::ReadDir)>, ()> {
    let Some(base) = cstr_path(data_dir) else {
        return Ok(None);
    };
    let dir = base.join(CRASH_SUBDIR);
    match fs::read_dir(&dir) {
        Ok(rd) => Ok(Some((dir, rd))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => {
            write_err_msg(
                err_buf,
                err_cap,
                &format!("sift: could not open directory \"{}\": {e}", dir.display()),
            );
            Err(())
        }
    }
}

/// Reap all leftover `run_*` markers, increment `cnt_*`, and fill `events_out[0..*count_out]`.
/// Returns `0` on OK, `1` on I/O error, `2` on malformed marker/counter (`SIFT_DAMAGE_OTHER_DATA`).
///
/// # Safety
/// `data_dir` is NUL-terminated; `events_out` holds `max_events`; `count_out` and `err_buf` valid.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_crash_reap_leftovers(
    data_dir: *const c_char,
    pid: i32,
    naptime_ms: u32,
    events_out: *mut CCrashReapEvent,
    max_events: u32,
    count_out: *mut u32,
    err_buf: *mut c_char,
    err_cap: usize,
) -> i32 {
    if !count_out.is_null() {
        // SAFETY: `count_out` validated non-null.
        unsafe { *count_out = 0 };
    }
    let (dir, entries) = match open_crash_dir(data_dir, err_buf, err_cap) {
        Ok(Some(pair)) => pair,
        Ok(None) => return 0,
        Err(()) => return 1,
    };
    let mut emitted = 0u32;
    for entry_res in entries {
        let Ok(ent) = entry_res else {
            continue;
        };
        let fname = ent.file_name();
        let Some(name_str) = fname.to_str() else {
            continue;
        };
        if !name_str.starts_with("run_") {
            continue;
        }
        let fpath = ent.path();
        let raw = match fs::read_to_string(&fpath) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                write_err_msg(
                    err_buf,
                    err_cap,
                    &format!(
                        "sift: could not open crash marker \"{}\": {e}",
                        fpath.display()
                    ),
                );
                return 1;
            }
        };
        if let Err(msg) = unlink_ignore_enoent(&fpath) {
            write_err_msg(err_buf, err_cap, &msg);
            return 1;
        }
        let mut parts = raw.split_whitespace();
        let parsed = (|| -> Option<(u32, u32, u8)> {
            let db = parts.next()?.parse::<u32>().ok()?;
            let rel = parts.next()?.parse::<u32>().ok()?;
            let kind = parts.next()?.parse::<u32>().ok()? as u8;
            Some((db, rel, kind))
        })();
        let Some((db, rel, kind)) = parsed else {
            write_err_msg(
                err_buf,
                err_cap,
                &format!("sift: malformed crash marker \"{}\"", fpath.display()),
            );
            return 2;
        };
        let prev = match read_crash_count(&dir, db, rel, kind) {
            Ok(v) => v,
            Err((rc, msg)) => {
                write_err_msg(err_buf, err_cap, &msg);
                return rc;
            }
        };
        let crashes = prev.saturating_add(1);
        let cpath = dir.join(format!("cnt_{db}_{rel}_{kind}"));
        if let Err(msg) = write_atomic(&cpath, &format!("{crashes}\n"), pid, "crash counter") {
            write_err_msg(err_buf, err_cap, &msg);
            return 1;
        }
        let escalate = crashes >= CRASH_LIMIT;
        let mk = maint_kind_from_u8(kind);
        let backoff_us = if escalate {
            0
        } else {
            kind_backoff_us(mk, crashes, naptime_ms)
        };
        if !events_out.is_null() && emitted < max_events {
            // SAFETY: `emitted < max_events` within caller-owned output buffer.
            unsafe {
                *events_out.add(emitted as usize) = CCrashReapEvent {
                    db,
                    rel,
                    kind,
                    escalate,
                    crashes,
                    backoff_us,
                };
            }
            emitted += 1;
        }
    }
    if !count_out.is_null() {
        // SAFETY: `count_out` validated non-null.
        unsafe { *count_out = emitted };
    }
    0
}

/// Walk `cnt_<db>_<rel>_*`: if `clear` is true, unlink them; otherwise check if max >= CRASH_LIMIT
/// and write reason into `reason_buf`. Returns:
/// - `0`: OK, below threshold (or cleared)
/// - `1`: OK, `>= CRASH_LIMIT` (reason written into `reason_buf`)
/// - `-1`: I/O error (message in `err_buf`)
/// - `-2`: malformed counter file (message in `err_buf`)
///
/// # Safety
/// `data_dir` is NUL-terminated; buffers are writable up to their stated capacities.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_crash_walk_rel(
    data_dir: *const c_char,
    db: u32,
    rel: u32,
    clear: bool,
    reason_buf: *mut c_char,
    reason_cap: usize,
    err_buf: *mut c_char,
    err_cap: usize,
) -> i32 {
    let (dir, entries) = match open_crash_dir(data_dir, err_buf, err_cap) {
        Ok(Some(pair)) => pair,
        Ok(None) => return 0,
        Err(()) => return -1,
    };
    let prefix = format!("cnt_{db}_{rel}_");
    let mut max_crashes = 0u32;
    for entry_res in entries {
        let Ok(ent) = entry_res else {
            continue;
        };
        let fname = ent.file_name();
        let Some(name_str) = fname.to_str() else {
            continue;
        };
        let Some(rest) = name_str.strip_prefix(&prefix) else {
            continue;
        };
        if clear {
            if let Err(msg) = unlink_ignore_enoent(&ent.path()) {
                write_err_msg(err_buf, err_cap, &msg);
                return -1;
            }
        } else if let Ok(kind_u32) = rest.parse::<u32>() {
            match read_crash_count(&dir, db, rel, kind_u32 as u8) {
                Ok(c) => max_crashes = max_crashes.max(c),
                Err((rc, msg)) => {
                    write_err_msg(err_buf, err_cap, &msg);
                    return -rc;
                }
            }
        }
    }
    if !clear && max_crashes >= CRASH_LIMIT {
        write_err_msg(
            reason_buf,
            reason_cap,
            &format!("maintenance crashed the server {max_crashes} times"),
        );
        return 1;
    }
    0
}
