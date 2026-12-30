use crate::sys::runtime::maint::sched::maint_kind_from_u8;
use core::ffi::{CStr, c_char, c_int};
use core::sync::atomic::AtomicU64;
use sift_maint::crash::CRASH_LIMIT;
pub use sift_maint::crash_fs::CCrashReapEvent;
use sift_maint::crash_fs::{
    CRASH_SUBDIR, ensure_crash_dir, read_crash_count, unlink_ignore_enoent, write_atomic,
};
use sift_maint::horizon::wraparound_urgent;
pub use sift_maint::horizon_ring::{
    CHorizonSample, CStandbyHorizon, CStandbyResult, CWalSenderSample,
};
use sift_maint::horizon_ring::{evaluate_standby_c, horizon_ring_lagged, horizon_ring_record};
use sift_maint::step_fsm::kind_backoff_us;
use sift_maint::vacuum_policy::{
    VacuumPolicyAction, VacuumRewritePolicy, rewrite_budget, rewrite_cap,
};
use sift_maint::wal_budget::{WalRateBucket, f2_step_budget, pace_deadline_us, pace_units};
use std::fs;
use std::path::PathBuf;
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_horizon_ring_init(r: *mut CStandbyHorizon) {
    if r.is_null() {
        return;
    }
    unsafe { *r = CStandbyHorizon::default() };
}
pub unsafe fn sift_horizon_ring_record(r: *mut CStandbyHorizon, now: i64, raw: u64) -> bool {
    if r.is_null() {
        return false;
    }
    horizon_ring_record(unsafe { &*r }, now, raw)
}
pub unsafe fn sift_rs_horizon_ring_lagged(r: *const CStandbyHorizon, now: i64, raw: u64) -> u64 {
    if r.is_null() {
        return raw;
    }
    horizon_ring_lagged(unsafe { &*r }, now, raw)
}
pub fn sift_rs_horizon_wraparound_urgent(
    next_xid: u32,
    oldest_xid: u32,
    freeze_max_age: i32,
) -> bool {
    wraparound_urgent(next_xid, oldest_xid, freeze_max_age.max(0) as u32)
}
pub fn sift_f2_pace_deadline_us(now_us: u64, wal_due_us: u64, units: u32, delay_ms: c_int) -> u64 {
    pace_deadline_us(now_us, wal_due_us, units, delay_ms)
}
pub fn sift_rs_f2_pace_units(acc: &mut u64, npages: u64) -> u32 {
    pace_units(&mut *acc, npages)
}
pub fn sift_rs_f2_step_budget(sync_standby_active: bool) -> u64 {
    f2_step_budget(sync_standby_active)
}
pub unsafe fn sift_rs_wal_reserve(bucket: *mut u64, now_us: u64, bytes: u64, kbps: i32) -> u64 {
    if bucket.is_null() {
        return now_us;
    }
    let atom = unsafe { &*bucket.cast::<AtomicU64>() };
    WalRateBucket::reserve_atomic(atom, now_us, bytes, kbps)
}
pub fn sift_rs_standby_evaluate(
    insert_lsn: u64,
    samples: &[CWalSenderSample],
    sync_only: bool,
    standby_conflicts: bool,
    out: &mut CStandbyResult,
) {
    *out = evaluate_standby_c(insert_lsn, samples, sync_only, standby_conflicts);
}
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
fn cstr_path(p: *const c_char) -> Option<PathBuf> {
    if p.is_null() {
        return None;
    }
    let s = unsafe { CStr::from_ptr(p) }.to_str().ok()?;
    Some(PathBuf::from(s))
}
fn write_err_msg(dst: *mut c_char, cap: usize, msg: &str) {
    if !dst.is_null() && cap > 0 {
        let bytes = msg.as_bytes();
        let n = bytes.len().min(cap - 1);
        unsafe { sift_pg_base::guard::write_cstr(dst.cast::<u8>(), &bytes[..n]) };
    }
}
#[derive(Debug)]
pub struct SiftRsCrashBeginArgs {
    pub data_dir: *const c_char,
    pub worker: i32,
    pub db: u32,
    pub rel: u32,
    pub kind: u8,
    pub pid: i32,
    pub err_buf: *mut c_char,
    pub err_cap: usize,
}
pub fn sift_rs_crash_begin(
    SiftRsCrashBeginArgs {
        data_dir,
        worker,
        db,
        rel,
        kind,
        pid,
        err_buf,
        err_cap,
    }: SiftRsCrashBeginArgs,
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
pub fn sift_rs_crash_end(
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
pub fn sift_rs_crash_count_delete(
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
#[derive(Debug)]
pub struct SiftRsCrashReapLeftoversArgs<'a0> {
    pub data_dir: *const c_char,
    pub pid: i32,
    pub naptime_ms: u32,
    pub events_out: *mut CCrashReapEvent,
    pub max_events: u32,
    pub count_out: &'a0 mut u32,
    pub err_buf: *mut c_char,
    pub err_cap: usize,
}
pub unsafe fn sift_rs_crash_reap_leftovers(
    SiftRsCrashReapLeftoversArgs {
        data_dir,
        pid,
        naptime_ms,
        events_out,
        max_events,
        count_out,
        err_buf,
        err_cap,
    }: SiftRsCrashReapLeftoversArgs<'_>,
) -> i32 {
    *count_out = 0;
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
    *count_out = emitted;
    0
}
#[derive(Debug)]
pub struct SiftRsCrashWalkRelArgs {
    pub data_dir: *const c_char,
    pub db: u32,
    pub rel: u32,
    pub clear: bool,
    pub reason_buf: *mut c_char,
    pub reason_cap: usize,
    pub err_buf: *mut c_char,
    pub err_cap: usize,
}
pub fn sift_rs_crash_walk_rel(
    SiftRsCrashWalkRelArgs {
        data_dir,
        db,
        rel,
        clear,
        reason_buf,
        reason_cap,
        err_buf,
        err_cap,
    }: SiftRsCrashWalkRelArgs,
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
