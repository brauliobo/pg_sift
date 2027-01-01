use core::ffi::c_int;
use sift_maint::crash::CRASH_LIMIT;
pub use sift_maint::crash_fs::CCrashReapEvent;
use sift_maint::crash_fs::{CRASH_SUBDIR, ensure_crash_dir, read_crash_count, unlink_ignore_enoent, write_atomic};
use sift_maint::horizon::wraparound_urgent;
use sift_maint::horizon_ring::evaluate_standby_c;
pub use sift_maint::horizon_ring::{CHorizonSample, CStandbyHorizon, CStandbyResult, CWalSenderSample};
use sift_maint::step_fsm::kind_backoff_us;
use sift_maint::vacuum_policy::{VacuumPolicyAction, VacuumRewritePolicy, rewrite_budget, rewrite_cap};
use sift_maint::wal_budget::{f2_step_budget, pace_deadline_us, pace_units};
use std::fs;
use std::path::{Path, PathBuf};
pub fn sift_rs_horizon_wraparound_urgent(next_xid: u32, oldest_xid: u32, freeze_max_age: i32) -> bool {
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
pub fn sift_rs_crash_begin(base: &Path, worker: i32, db: u32, rel: u32, kind: u8, pid: i32) -> Result<(), String> {
    let dir = ensure_crash_dir(base)?;
    let path = dir.join(format!("run_{worker}"));
    let line = format!("{db} {rel} {kind} {pid}\n");
    write_atomic(&path, &line, pid, "crash marker")
}
pub fn sift_rs_crash_end(base: &Path, worker: i32) -> Result<(), String> {
    unlink_ignore_enoent(&base.join(CRASH_SUBDIR).join(format!("run_{worker}")))
}
pub fn sift_rs_crash_count_delete(base: &Path, db: u32, rel: u32, kind: u8) -> Result<(), String> {
    unlink_ignore_enoent(&base.join(CRASH_SUBDIR).join(format!("cnt_{db}_{rel}_{kind}")))
}
type CrashResult<T> = Result<T, (i32, String)>;
fn open_crash_dir(base: &Path) -> CrashResult<Option<(PathBuf, fs::ReadDir)>> {
    let dir = base.join(CRASH_SUBDIR);
    match fs::read_dir(&dir) {
        Ok(rd) => Ok(Some((dir, rd))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err((1, format!("sift: could not open directory \"{}\": {e}", dir.display()))),
    }
}
pub fn sift_rs_crash_reap_leftovers(
    base: &Path,
    pid: i32,
    naptime_ms: u32,
    events: &mut [CCrashReapEvent],
) -> CrashResult<usize> {
    let Some((dir, entries)) = open_crash_dir(base)? else { return Ok(0) };
    let mut emitted = 0;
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
            Err(e) => return Err((1, format!("sift: could not open crash marker \"{}\": {e}", fpath.display()))),
        };
        unlink_ignore_enoent(&fpath).map_err(|msg| (1, msg))?;
        let mut parts = raw.split_whitespace();
        let parsed = (|| -> Option<(u32, u32, u8)> {
            let db = parts.next()?.parse::<u32>().ok()?;
            let rel = parts.next()?.parse::<u32>().ok()?;
            let kind = parts.next()?.parse::<u32>().ok()? as u8;
            Some((db, rel, kind))
        })();
        let Some((db, rel, kind)) = parsed else {
            return Err((2, format!("sift: malformed crash marker \"{}\"", fpath.display())));
        };
        let prev = read_crash_count(&dir, db, rel, kind)?;
        let crashes = prev.saturating_add(1);
        let cpath = dir.join(format!("cnt_{db}_{rel}_{kind}"));
        write_atomic(&cpath, &format!("{crashes}\n"), pid, "crash counter").map_err(|msg| (1, msg))?;
        let escalate = crashes >= CRASH_LIMIT;
        let mk = sift_maint::types::MaintKind::from_u8(kind);
        let backoff_us = if escalate { 0 } else { kind_backoff_us(mk, crashes, naptime_ms) };
        if let Some(slot) = events.get_mut(emitted) {
            *slot = CCrashReapEvent { db, rel, kind, escalate, crashes, backoff_us };
            emitted += 1;
        }
    }
    Ok(emitted)
}
pub fn sift_rs_crash_walk_rel(base: &Path, db: u32, rel: u32, clear: bool) -> CrashResult<Option<String>> {
    let Some((dir, entries)) = open_crash_dir(base)? else { return Ok(None) };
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
            unlink_ignore_enoent(&ent.path()).map_err(|msg| (1, msg))?;
        } else if let Ok(kind) = rest.parse::<u32>() {
            max_crashes = max_crashes.max(read_crash_count(&dir, db, rel, kind as u8)?);
        }
    }
    Ok((!clear && max_crashes >= CRASH_LIMIT).then(|| format!("maintenance crashed the server {max_crashes} times")))
}
