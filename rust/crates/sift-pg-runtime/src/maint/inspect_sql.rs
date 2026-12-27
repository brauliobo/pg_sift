//! Rust replacement for `maint_inspect_host.c`:
//! Maintenance
//! inspection SQL functions (`sift_maint_queue`, `sift_maint_pacer`,
//! `sift_maint_worker_blocker_sql`, `sift_maint_blocker`, `sift_rel_observability`,
//! `sift_runtime_capabilities`, `sift_maint_rss`, `sift_maint_history`),
//! `sift_maint_worker_blocker`, and `sift_maint_collect_blockers`.

use super::maintenance_pg::{self, Request};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};

use sift_abi::pg::{BOOLOID, INT4OID, INT8OID, OIDOID, TEXTOID, TIMESTAMPTZOID};
use sift_host::SiftError;

use crate::crt::memtrack::{
    sift_mem_heap_free_bytes, sift_mem_maint_kb, sift_mem_rss_anon_bytes, sift_mem_trim_os,
};
use crate::crt::progress::sift_progress_last;
use crate::crt::progress_sql::sift_progress_sum;
use crate::csys::sql_api::{sift_api_am_name, sift_api_shrink_blocked_by};
use crate::shm::maint_jobs::{sift_maint_job_name, sift_maint_phase_name};
use crate::shm::maint_snapshot::{
    sift_maint_outcome_name, sift_maint_skip_name, sift_maint_snapshot,
};
use crate::shm::maint_types::{CMaintRow, CMaintStatus};
use crate::table::am::wal::sift_tbl_rmgr_active;
use sift_pg_agg_plan::plan::maint::inspect::{
    CMaintDiag, CMaintHistoryEntry, CMaintObsView, CMaintRelObs, SIFT_MAINT_HISTORY_SLOTS,
    sift_maint_obs_read, sift_rs_maint_capacity_blocker, sift_rs_maint_derived_trigger_name,
    sift_rs_maint_history_collect, sift_rs_maint_pacer_mode_name, sift_rs_maint_pool_name,
    sift_rs_maint_rebuild_reasons, sift_rs_maint_tally_summary, sift_rs_maint_worker_blocker_fmt,
};
use sift_pg_agg_plan::plan::maint::orch_ext::sift_maint_launcher_preloaded;

use super::pace_crash::sift_maint_standby_blocks_tail;
use super::pacer::{CPacerSnapshot, sift_pacer_snapshot};
use super::runtime::{sift_maint_blocker_reason, sift_maint_diag, sift_maint_table};
use super::{
    RELPERSISTENCE_TEMP, SIFT_MAINT_MODE_DYNAMIC, SIFT_MAINT_SLOTS, SIFT_SKIP_NONE,
    SIFT_SKIP_STANDBY_STREAM, fetch_shmem_ptrs, leaf_q, my_db_id, now_ts, pg_call,
    recovery_in_progress, server_host_ptr, sift_cache_discard_all, sift_cache_total_bytes,
    sift_may_read_stats, sift_vm_rmgr_active,
};
use crate::abi::consts::REGCLASSOID;

const SIFT_MHIST_MANUAL: u8 = 1;
const SIFT_MHIST_HAS_BLOCKS: u8 = 2;

const HISTORY_TYPES: [u32; 19] = [
    REGCLASSOID,
    TEXTOID,
    TEXTOID,
    TEXTOID,
    TEXTOID,
    TIMESTAMPTZOID,
    TIMESTAMPTZOID,
    INT8OID,
    INT8OID,
    INT8OID,
    INT8OID,
    INT8OID,
    INT8OID,
    INT8OID,
    INT8OID,
    INT8OID,
    TEXTOID,
    TEXTOID,
    TEXTOID,
];

const OBS_TYPES: [u32; 11] = [
    INT8OID,
    INT8OID,
    INT8OID,
    INT8OID,
    INT8OID,
    INT8OID,
    TEXTOID,
    TIMESTAMPTZOID,
    INT8OID,
    INT8OID,
    INT8OID,
];

pub unsafe fn host_obs_view(m: *mut sift_abi::HostMaintTable, out: *mut CMaintObsView) {
    let p = fetch_shmem_ptrs(m);
    // SAFETY: `out` is writable and `p` holds exact pointers from `sift_maint_shmem_ptrs`.
    unsafe {
        *out = CMaintObsView {
            rel_obs: p[59].cast(),
            rel_obs_next: p[60].cast(),
            rel_head: p[41].cast(),
            slot: p[16].cast(),
            history: p[61].cast(),
            history_seq: p[62].cast(),
            history_next: p[63].cast(),
            rss_checks: p[64].cast(),
            rss_trim_count: p[65].cast(),
            rss_released_bytes: p[66].cast(),
            rss_peak_rss_bytes: p[67].cast(),
            rss_last_rss_before: p[68].cast(),
            rss_last_rss_after: p[69].cast(),
            rss_last_budget_bytes: p[70].cast(),
        };
    }
}

pub fn host_phase_visit_obs(which: c_int) {
    let _ = leaf_q(3, (which as usize) as *const c_void, ptr::null(), 15);
}

pub unsafe fn host_rss_sample(
    budget_out: *mut u64,
    rss_before_out: *mut u64,
    cache_bytes_out: *mut u64,
    heap_free_out: *mut u64,
) {
    // SAFETY: out pointers are writable.
    unsafe {
        *budget_out = (sift_mem_maint_kb() as u64) * 1024;
        *rss_before_out = sift_mem_rss_anon_bytes();
        *cache_bytes_out = sift_cache_total_bytes() as u64;
        *heap_free_out = sift_mem_heap_free_bytes() as u64;
    }
}

pub fn host_rss_trim(full_trim: bool) -> u64 {
    if full_trim {
        // SAFETY: discards cache entries.
        unsafe { sift_cache_discard_all() };
    }
    sift_mem_trim_os();
    sift_mem_rss_anon_bytes()
}

pub fn host_rss_log(before: u64, after: u64, released: u64, budget: u64) {
    pg_call(|| {
        let mut a = maintenance_pg::SiftDamageOtherData {
            number1: 6,
            value0: before,
            value1: after,
            value2: released,
            value3: budget,
            ..Default::default()
        };
        a.execute()
    });
}

pub unsafe fn host_fill_progress(rel: u32, e: *mut CMaintHistoryEntry) {
    let _ = leaf_q(3, 5usize as *const c_void, ptr::null(), 15);
    let h = sift_progress_last();
    if h.is_null() {
        return;
    }
    // SAFETY: `h` and `e` are valid.
    unsafe {
        let hist = &*h;
        let ent = &mut *e;
        let mut prog_written = 0i64;
        for r in hist.rows.iter().take(hist.count.max(0) as usize) {
            if r.rel != rel || (ent.started_at != 0 && r.started < ent.started_at) {
                continue;
            }
            if r.phase == 135 {
                let s = sift_progress_sum(r);
                let is_scan = CStr::from_ptr(r.label.as_ptr()).to_bytes() == b"scan";
                if is_scan {
                    ent.scanned_rows += s.done as i64;
                    ent.copied_rows += r.copied as i64;
                    ent.carried_rows += r.carried as i64;
                    ent.rebuild_reasons |= r.rebuild_reasons;
                    prog_written += if r.refresh_recorded && r.unique_written_bytes > 0 {
                        r.unique_written_bytes as i64
                    } else {
                        s.bytes as i64
                    };
                } else {
                    prog_written += s.bytes as i64;
                }
            }
        }
        if ent.bytes_written == 0 && prog_written > 0 {
            ent.bytes_written = prog_written;
        }
    }
}

pub fn host_rel_am_id(rel: u32) -> u8 {
    let mut am_id = 0u8;
    pg_call(|| {
        let mut a = maintenance_pg::ApiAmByOid {
            value0: 0,
            value1: 0,
            value2: u64::from(rel),
            ..Default::default()
        };
        a.execute()?;
        if a.value0 != 0 {
            am_id = (a.number1 + 1) as u8;
        }
        Ok(())
    });
    am_id
}

pub fn host_now() -> i64 {
    now_ts()
}

/* ---- Helpers for PG text/row/SRF building ---- */

fn cstr_datum(p: *const c_char) -> Result<usize, SiftError> {
    let mut a = maintenance_pg::CstringToText {
        arg0: (p.cast_mut()).cast(),
        ..Default::default()
    };
    a.execute()?;
    Ok(a.value0 as usize)
}

fn emit_row(op: i64, fc: *mut c_void, v: &[usize], nulls: &[bool]) -> Result<usize, SiftError> {
    let pointers = (fc, v.as_ptr().cast_mut(), nulls.as_ptr().cast_mut());
    if op == 1 {
        let mut put = maintenance_pg::TuplestorePutvalues {
            arg0: (pointers.0),
            arg1: (pointers.1).cast(),
            arg2: (pointers.2).cast(),
        };
        put.execute()?;
        Ok(0)
    } else {
        let mut row = maintenance_pg::ResultRow {
            arg0: (pointers.0),
            arg1: (pointers.1).cast(),
            arg2: (pointers.2).cast(),
            ..Default::default()
        };
        row.execute()?;
        Ok(row.value0 as usize)
    }
}

fn check_stats_row(
    fc: *mut c_void,
    types: &[u32],
    fn_name: &'static CStr,
    read_stats: bool,
    relid: u32,
) -> Result<bool, SiftError> {
    let mut a = maintenance_pg::ApiCheckDesc52 {
        arg0: (fc),
        arg1: (types.as_ptr().cast_mut()).cast(),
        arg2: (fn_name.as_ptr().cast_mut()).cast(),
        number1: types.len() as i64,
        value0: 0,
        value1: u64::from(read_stats),
        value2: u64::from(relid),
    };
    a.execute()?;
    Ok(a.value0 != 0)
}

fn queue_copy(rows: *mut CMaintRow, status: &mut CMaintStatus) -> c_int {
    let m = sift_maint_table();
    *status = CMaintStatus::default();
    if m.is_null() {
        0
    } else {
        // SAFETY: `m`, `rows`, `status` are valid.
        unsafe { sift_maint_snapshot(m, server_host_ptr(), rows, status) }
    }
}

/* ---- Exported C helpers ---- */

pub unsafe fn sift_maint_worker_blocker(diag: *const CMaintDiag) -> *const c_char {
    let mut buf: [c_char; 256] = [0; 256];
    let mwp = leaf_q(1, ptr::null(), ptr::null(), 11) as i64 as c_int;
    // SAFETY: `diag` and `buf` are valid.
    if unsafe {
        sift_rs_maint_worker_blocker_fmt(
            diag,
            recovery_in_progress(),
            mwp,
            buf.as_mut_ptr(),
            buf.len(),
        )
    } == 0
    {
        return ptr::null();
    }
    let mut out = ptr::null();
    pg_call(|| {
        let mut a = maintenance_pg::Pstrdup {
            arg0: (buf.as_mut_ptr()).cast(),
            ..Default::default()
        };
        a.execute()?;
        out = a.value0 as usize as *const c_char;
        Ok(())
    });
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_collect_blockers(
    rel: *mut sift_abi::HostRel,
    out: *mut usize,
) -> c_int {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut n = 0usize;
        pg_call(|| {
            let diag = sift_maint_diag();
            let mut buf: [c_char; 256] = [0; 256];
            let mut push = |p: *const c_char| -> Result<(), SiftError> {
                let d = cstr_datum(p)?;
                *out.add(n) = d;
                n += 1;
                Ok(())
            };
            if !diag.async_on {
                push(c"sift.async_maintenance is off".as_ptr())?;
            }
            if recovery_in_progress() {
                push(c"standby".as_ptr())?;
            }
            if leaf_q(2, rel.cast(), ptr::null(), 16) as u8 == RELPERSISTENCE_TEMP {
                push(c"temporary table".as_ptr())?;
            }
            let mwp = leaf_q(1, ptr::null(), ptr::null(), 11) as i64 as c_int;
            if sift_rs_maint_capacity_blocker(
                &diag,
                recovery_in_progress(),
                mwp,
                buf.as_mut_ptr(),
                buf.len(),
            ) > 0
            {
                push(buf.as_ptr())?;
            }
            Ok(())
        });
        n as c_int
    }
}

/* ---- Unified SQL Entrypoint Dispatcher (`sift_rs_maint_sql`) ---- */

fn sql_maint_queue(fc: *mut c_void) -> Result<usize, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        const MAINT_STATUS_TYPES: [u32; 28] = [
            INT4OID,
            OIDOID,
            INT8OID,
            TEXTOID,
            TEXTOID,
            INT4OID,
            INT8OID,
            INT8OID,
            INT8OID,
            TIMESTAMPTZOID,
            BOOLOID,
            TEXTOID,
            TEXTOID,
            INT8OID,
            INT8OID,
            TEXTOID,
            INT4OID,
            TIMESTAMPTZOID,
            TEXTOID,
            TIMESTAMPTZOID,
            TIMESTAMPTZOID,
            INT8OID,
            INT8OID,
            INT8OID,
            INT8OID,
            INT8OID,
            TEXTOID,
            INT8OID,
        ];
        let mut ia = maintenance_pg::ApiCheckDesc {
            arg0: (fc),
            arg1: (MAINT_STATUS_TYPES.as_ptr().cast_mut()).cast(),
            number1: 11,
            number2: 28,
        };
        ia.execute()?;
        let mut rows: Vec<CMaintRow> = vec![core::mem::zeroed(); SIFT_MAINT_SLOTS];
        let mut status = CMaintStatus::default();
        let n = queue_copy(rows.as_mut_ptr(), &mut status);
        let my_db = my_db_id();
        for q in rows.iter().take(n.max(0) as usize) {
            if q.db != my_db {
                continue;
            }
            let mut ma = maintenance_pg::MayInspectRel {
                value0: 0,
                value1: u64::from(q.rel),
                value2: 0,
            };
            ma.execute()?;
            if ma.value0 == 0 {
                continue;
            }
            let (mut committed, mut idle, mut ended) = (0u64, 0u64, 0u64);

            sift_rs_maint_tally_summary(
                q.tally.outcome.as_ptr(),
                &mut committed,
                &mut idle,
                &mut ended,
            );
            let mut sa = maintenance_pg::UnpackSqlState {
                number1: i64::from(q.last_sqlstate as i32),
                ..Default::default()
            };
            sa.execute()?;
            let sqlst = sa.value0 as usize as *const c_char;
            let v: [usize; 28] = [
                q.pid as isize as usize,
                q.rel as usize,
                q.part_id as usize,
                cstr_datum(sift_maint_job_name(q.kind, q.tier))?,
                cstr_datum(sift_maint_phase_name(q.phase))?,
                q.priority as isize as usize,
                q.done as usize,
                q.total as usize,
                q.bytes_written as usize,
                q.started_at as usize,
                usize::from(q.queued),
                cstr_datum(sift_maint_skip_name(q.last_skip))?,
                cstr_datum(sqlst)?,
                q.live.wal_bytes as usize,
                q.live.object_bytes as usize,
                cstr_datum(sift_rs_maint_pool_name(q.pid, q.live.pool, q.tier))?,
                q.live.aux_workers as isize as usize,
                q.not_before as usize,
                cstr_datum(sift_maint_skip_name(q.blocker))?,
                q.blocked_until as usize,
                q.first_due as usize,
                q.tally.claims as usize,
                committed as usize,
                idle as usize,
                q.tally.coalesced as usize,
                q.tally.reruns as usize,
                cstr_datum(sift_maint_outcome_name(q.tally.last as i32))?,
                q.tally.wal_bytes as usize,
            ];
            let mut nulls = [false; 28];
            nulls[0] = q.pid == 0;
            nulls[11] = q.last_skip == SIFT_SKIP_NONE;
            nulls[12] = q.last_sqlstate == 0;
            nulls[17] = q.not_before == 0;
            nulls[18] = !q.queued || q.blocker == SIFT_SKIP_NONE;
            nulls[19] = q.blocked_until == 0;
            nulls[20] = q.first_due == 0;
            nulls[26] = ended == 0;
            emit_row(1, fc, &v, &nulls)?;
        }
        Ok(0)
    }
}

fn sql_maint_history(fc: *mut c_void) -> Result<usize, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let _ = leaf_q(3, 3usize as *const c_void, ptr::null(), 15);
        let mut args = [0u64; 4];
        let _ = leaf_q(3, fc, args.as_mut_ptr().cast(), 12);
        let filter_rel = if args[1] != 0 { 0 } else { args[2] as u32 };
        let mut ia = maintenance_pg::ApiCheckDesc {
            arg0: (fc),
            arg1: (HISTORY_TYPES.as_ptr().cast_mut()).cast(),
            number1: 19,
            number2: 19,
        };
        ia.execute()?;
        let m = sift_maint_table();
        if m.is_null() {
            return Ok(0);
        }
        let mut rows = vec![CMaintHistoryEntry::default(); SIFT_MAINT_HISTORY_SLOTS];
        let n = sift_rs_maint_history_collect(m, my_db_id(), filter_rel, rows.as_mut_ptr());
        for e in rows.iter().take(n.max(0) as usize) {
            let mut ma = maintenance_pg::MayInspectRel {
                value0: 0,
                value1: u64::from(e.rel),
                value2: 1,
            };
            ma.execute()?;
            if ma.value0 == 0 {
                continue;
            }
            let am_name = if e.am > 0 {
                sift_api_am_name(u32::from(e.am - 1))
            } else {
                let mut aa = maintenance_pg::ApiAmByOid {
                    value0: 0,
                    value1: 1,
                    value2: u64::from(e.rel),
                    ..Default::default()
                };
                aa.execute()?;
                if aa.value0 != 0 {
                    sift_api_am_name(aa.number1 as u32)
                } else {
                    ptr::null()
                }
            };
            let trig = sift_rs_maint_derived_trigger_name(u32::from(e.trigger));
            let _ = leaf_q(3, 4usize as *const c_void, ptr::null(), 15);
            let mut rbuf: [c_char; 128] = [0; 128];
            let rlen =
                sift_rs_maint_rebuild_reasons(e.rebuild_reasons, rbuf.as_mut_ptr(), rbuf.len());
            let shrink_skip = sift_api_shrink_blocked_by(e.shrink_blocked);
            let mut v = [0usize; 19];
            let mut nulls = [false; 19];
            v[0] = e.rel as usize;
            nulls[1] = am_name.is_null();
            if !am_name.is_null() {
                v[1] = cstr_datum(am_name)?;
            }
            let job_p = if (e.flags & SIFT_MHIST_MANUAL) != 0 {
                c"maintain".as_ptr()
            } else {
                sift_maint_job_name(u32::from(e.kind), u32::from(e.tier))
            };
            v[2] = cstr_datum(job_p)?;
            v[3] = cstr_datum(sift_maint_outcome_name(i32::from(e.step)))?;
            nulls[4] = trig.is_null();
            if !trig.is_null() {
                v[4] = cstr_datum(trig)?;
            }
            v[5] = e.started_at as usize;
            v[6] = e.finished_at as usize;
            v[7] = e.duration_ms as usize;
            v[8] = e.scanned_rows as usize;
            v[9] = e.copied_rows as usize;
            v[10] = e.carried_rows as usize;
            v[11] = e.bytes_written as usize;
            v[12] = e.wal_bytes as usize;
            if (e.flags & SIFT_MHIST_HAS_BLOCKS) != 0 {
                v[13] = e.blocks_before as usize;
                v[14] = e.blocks_after as usize;
                v[15] = e.blocks_shrunk.max(0) as usize;
            } else {
                nulls[13] = true;
                nulls[14] = true;
                nulls[15] = true;
            }
            nulls[16] = rlen == 0;
            if rlen > 0 {
                v[16] = cstr_datum(rbuf.as_ptr())?;
            }
            nulls[17] = shrink_skip.is_null();
            if !shrink_skip.is_null() {
                v[17] = cstr_datum(shrink_skip)?;
            }
            nulls[18] = e.sqlstate == 0;
            if e.sqlstate != 0 {
                let mut sa = maintenance_pg::UnpackSqlState {
                    number1: i64::from(e.sqlstate as i32),
                    ..Default::default()
                };
                sa.execute()?;
                v[18] = cstr_datum(sa.value0 as usize as *const c_char)?;
            }
            emit_row(1, fc, &v, &nulls)?;
        }
        Ok(0)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_sql(fc: *mut c_void, which: i32) -> usize {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if which == 8 {
            return super::step_drain_ops::sql_f2_or_f1_maint(fc.cast(), c"sift.promote()", false);
        }
        if which == 9 {
            return super::step_drain_ops::sql_f2_or_f1_maint(fc.cast(), c"sift.merge()", true);
        }
        let mut out = 0usize;
        pg_call(|| {
            out = match which {
                0 => sql_maint_queue(fc)?,
                1 => {
                    const PACER_TYPES: [u32; 5] = [INT4OID, INT4OID, TEXTOID, INT4OID, INT4OID];
                    let mut v = [0usize; 5];
                    let mut nulls = [false; 5];
                    if !check_stats_row(fc, &PACER_TYPES, c"sift_internal.maint_pacer", true, 0)? {
                        nulls.fill(true);
                        return emit_row(4, fc, &v, &nulls).map(|d| {
                            out = d;
                        });
                    }
                    let mut status = CMaintStatus::default();
                    let _ = queue_copy(ptr::null_mut(), &mut status);
                    let mut pace = CPacerSnapshot::default();
                    sift_pacer_snapshot(&mut pace);
                    let diag = sift_maint_diag();
                    v[0] = status.workers_active as usize;
                    v[1] = if diag.mode >= SIFT_MAINT_MODE_DYNAMIC {
                        diag.effective_max as isize as usize
                    } else {
                        0
                    };
                    v[2] = cstr_datum(sift_rs_maint_pacer_mode_name(pace.mode))?;
                    v[3] = pace.delay_ms as isize as usize;
                    v[4] = pace.active_oltp as usize;
                    emit_row(4, fc, &v, &nulls)?
                }
                2 => {
                    if !sift_may_read_stats() {
                        let _ = leaf_q(4, fc, ptr::null(), 13);
                        return Ok(());
                    }
                    let diag = sift_maint_diag();
                    let reason = sift_maint_worker_blocker(&diag);
                    if reason.is_null() {
                        let _ = leaf_q(4, fc, ptr::null(), 13);
                        return Ok(());
                    }
                    cstr_datum(reason)?
                }
                3 => {
                    let blocker = sift_maint_blocker_reason();
                    if !blocker.is_null() {
                        cstr_datum(blocker)?
                    } else if sift_maint_standby_blocks_tail() {
                        cstr_datum(sift_maint_skip_name(SIFT_SKIP_STANDBY_STREAM))?
                    } else {
                        let _ = leaf_q(4, fc, ptr::null(), 13);
                        return Ok(());
                    }
                }
                4 => {
                    let _ = leaf_q(3, 2usize as *const c_void, ptr::null(), 15);
                    let mut args = [0u64; 4];
                    let _ = leaf_q(3, fc, args.as_mut_ptr().cast(), 12);
                    let relid = args[2] as u32;
                    let mut v = [0usize; 11];
                    let mut nulls = [false; 11];
                    if !check_stats_row(
                        fc,
                        &OBS_TYPES,
                        c"sift_internal.rel_observability",
                        false,
                        relid,
                    )? {
                        nulls.fill(true);
                        return emit_row(4, fc, &v, &nulls).map(|d| {
                            out = d;
                        });
                    }
                    let m = sift_maint_table();
                    let mut obs = CMaintRelObs::default();
                    let mut next_run = 0i64;
                    if !m.is_null() {
                        let _ = sift_maint_obs_read(m, my_db_id(), relid, &mut obs, &mut next_run);
                    }
                    let trig = sift_rs_maint_derived_trigger_name(u32::from(obs.last_trigger));
                    v[0] = obs.runs as usize;
                    v[1] = obs.total_bytes_written as usize;
                    v[2] = obs.last_bytes_written as usize;
                    v[3] = obs.total_ms as usize;
                    v[4] = obs.reused_batches as usize;
                    v[5] = obs.rebuilt_batches as usize;
                    nulls[6] = trig.is_null();
                    if !trig.is_null() {
                        v[6] = cstr_datum(trig)?;
                    }
                    nulls[7] = next_run == 0;
                    if next_run != 0 {
                        v[7] = next_run as usize;
                    }
                    v[8] = obs.preagg_scans as usize;
                    v[9] = obs.delta_rows_overlaid as usize;
                    v[10] = obs.base_fallbacks as usize;
                    emit_row(4, fc, &v, &nulls)?
                }
                5 => {
                    const CAP_TYPES: [u32; 6] = [BOOLOID; 6];
                    let _ = check_stats_row(
                        fc,
                        &CAP_TYPES,
                        c"sift_internal.runtime_capabilities",
                        true,
                        0,
                    )?;
                    let pre = sift_maint_launcher_preloaded();
                    let vm = sift_vm_rmgr_active();
                    let tbl = sift_tbl_rmgr_active();
                    let v = [
                        usize::from(pre),
                        usize::from(vm && tbl),
                        usize::from(vm),
                        usize::from(tbl),
                        usize::from(pre),
                        usize::from(recovery_in_progress()),
                    ];
                    emit_row(4, fc, &v, &[false; 6])?
                }
                6 => {
                    const RSS_TYPES: [u32; 7] = [INT8OID; 7];
                    let mut v = [0usize; 7];
                    let mut nulls = [false; 7];
                    if !check_stats_row(fc, &RSS_TYPES, c"sift_internal.maint_rss", true, 0)? {
                        nulls.fill(true);
                        return emit_row(4, fc, &v, &nulls).map(|d| {
                            out = d;
                        });
                    }
                    let m = sift_maint_table();
                    if !m.is_null() {
                        let p = fetch_shmem_ptrs(m);
                        for (i, slot) in v.iter_mut().enumerate() {
                            *slot =
                                (*p[64 + i].cast::<AtomicU64>()).load(Ordering::Relaxed) as usize;
                        }
                    }
                    emit_row(4, fc, &v, &nulls)?
                }
                _ => sql_maint_history(fc)?,
            };
            Ok(())
        });
        out
    }
}
