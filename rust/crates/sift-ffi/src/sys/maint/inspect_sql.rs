//! Rust replacement for `maint_inspect_host.c`:
//! Direct Rust host hooks for `r3_ajsp_ffi::maint_inspect`, all 8 maintenance
//! inspection SQL functions (`sift_maint_queue`, `sift_maint_pacer`,
//! `sift_maint_worker_blocker_sql`, `sift_maint_blocker`, `sift_rel_observability`,
//! `sift_runtime_capabilities`, `sift_maint_rss`, `sift_maint_history`),
//! `sift_maint_worker_blocker`, and `sift_maint_collect_blockers`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};

use sift_abi::pg::{BOOLOID, INT4OID, INT8OID, OIDOID, TEXTOID, TIMESTAMPTZOID};
use sift_host::SiftError;

use crate::flip4_table_f2::tbl_wal::sift_tbl_rmgr_active;
use crate::r3_ajsp_ffi::maint_inspect::{
    CMaintDiag, CMaintHistoryEntry, CMaintObsView, CMaintRelObs, SIFT_MAINT_HISTORY_SLOTS,
    sift_maint_obs_read, sift_rs_maint_capacity_blocker, sift_rs_maint_derived_trigger_name,
    sift_rs_maint_history_collect, sift_rs_maint_pacer_mode_name, sift_rs_maint_pool_name,
    sift_rs_maint_rebuild_reasons, sift_rs_maint_tally_summary, sift_rs_maint_worker_blocker_fmt,
};
use crate::r3_ajsp_ffi::maint_orch_ext::sift_maint_launcher_preloaded;
use crate::sys::crt::memtrack::{
    sift_mem_heap_free_bytes, sift_mem_maint_kb, sift_mem_rss_anon_bytes, sift_mem_trim_os,
};
use crate::sys::crt::progress::sift_progress_last;
use crate::sys::crt::progress_sql::sift_progress_sum;
use crate::sys::csys::sql_api::{sift_api_am_name, sift_api_shrink_blocked_by};
use crate::sys::shm::maint_jobs::{sift_maint_job_name, sift_maint_phase_name};
use crate::sys::shm::maint_snapshot::{
    sift_maint_outcome_name, sift_maint_skip_name, sift_maint_snapshot,
};
use crate::sys::shm::maint_types::{CMaintRow, CMaintStatus};

use super::pace_crash::sift_maint_standby_blocks_tail;
use super::pacer::{CPacerSnapshot, sift_pacer_snapshot};
use super::runtime::{sift_maint_blocker_reason, sift_maint_diag, sift_maint_table};
use super::{
    RELPERSISTENCE_TEMP, SIFT_MAINT_MODE_DYNAMIC, SIFT_MAINT_SLOTS, SIFT_SKIP_NONE,
    SIFT_SKIP_STANDBY_STREAM, SiftPmLeafArgs, fetch_shmem_ptrs, leaf_op, leaf_q, my_db_id, now_ts,
    pg_call, recovery_in_progress, server_host_ptr, sift_cache_discard_all, sift_cache_total_bytes,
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

/* ---- Direct Rust host hooks for `r3_ajsp_ffi::maint_inspect` ---- */

pub(crate) unsafe fn host_obs_view(m: *mut c_void, out: *mut CMaintObsView) {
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

pub(crate) fn host_phase_visit_obs(which: c_int) {
    let _ = leaf_q(3, (which as usize) as *const c_void, ptr::null(), 15);
}

pub(crate) unsafe fn host_rss_sample(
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

pub(crate) fn host_rss_trim(full_trim: bool) -> u64 {
    if full_trim {
        // SAFETY: discards cache entries.
        unsafe { sift_cache_discard_all() };
    }
    sift_mem_trim_os();
    sift_mem_rss_anon_bytes()
}

pub(crate) fn host_rss_log(before: u64, after: u64, released: u64, budget: u64) {
    pg_call(|| {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 9;
        a.i[1] = 6;
        a.u[0] = before;
        a.u[1] = after;
        a.u[2] = released;
        a.u[3] = budget;
        leaf_op(3, &mut a)
    });
}

pub(crate) unsafe fn host_fill_progress(rel: u32, e: *mut CMaintHistoryEntry) {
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

pub(crate) fn host_rel_am_id(rel: u32) -> u8 {
    let mut am_id = 0u8;
    pg_call(|| {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 3;
        a.u[1] = 0;
        a.u[2] = u64::from(rel);
        leaf_op(5, &mut a)?;
        if a.u[0] != 0 {
            am_id = (a.i[1] + 1) as u8;
        }
        Ok(())
    });
    am_id
}

pub(crate) fn host_now() -> i64 {
    now_ts()
}

/* ---- Helpers for PG text/row/SRF building ---- */

fn cstr_datum(p: *const c_char) -> Result<usize, SiftError> {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 5;
    a.p[0] = p.cast_mut().cast();
    leaf_op(5, &mut a)?;
    Ok(a.u[0] as usize)
}

fn result_row(fc: *mut c_void, v: &[usize], nulls: &[bool]) -> Result<usize, SiftError> {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 4;
    a.p[0] = fc;
    a.p[1] = v.as_ptr().cast_mut().cast();
    a.p[2] = nulls.as_ptr().cast_mut().cast();
    leaf_op(5, &mut a)?;
    Ok(a.u[0] as usize)
}

fn check_stats_row(
    fc: *mut c_void,
    types: &[u32],
    fn_name: &'static CStr,
    read_stats: bool,
    relid: u32,
) -> Result<bool, SiftError> {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 2;
    a.i[1] = types.len() as i64;
    a.p[0] = fc;
    a.p[1] = types.as_ptr().cast_mut().cast();
    a.p[2] = fn_name.as_ptr().cast_mut().cast();
    a.u[1] = u64::from(read_stats);
    a.u[2] = u64::from(relid);
    leaf_op(5, &mut a)?;
    Ok(a.u[0] != 0)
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_worker_blocker(diag: *const CMaintDiag) -> *const c_char {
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
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 7;
        a.p[0] = buf.as_mut_ptr().cast();
        leaf_op(5, &mut a)?;
        out = a.u[0] as usize as *const c_char;
        Ok(())
    });
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_collect_blockers(rel: *mut c_void, out: *mut usize) -> c_int {
    let mut n = 0usize;
    pg_call(|| {
        let diag = sift_maint_diag();
        let mut buf: [c_char; 256] = [0; 256];
        let mut push = |p: *const c_char| -> Result<(), SiftError> {
            let d = cstr_datum(p)?;
            // SAFETY: caller provides `out` with room for at least 4 Datums.
            unsafe { *out.add(n) = d };
            n += 1;
            Ok(())
        };
        if !diag.async_on {
            push(c"sift.async_maintenance is off".as_ptr())?;
        }
        if recovery_in_progress() {
            push(c"standby".as_ptr())?;
        }
        if leaf_q(2, rel, ptr::null(), 16) as u8 == RELPERSISTENCE_TEMP {
            push(c"temporary table".as_ptr())?;
        }
        let mwp = leaf_q(1, ptr::null(), ptr::null(), 11) as i64 as c_int;
        // SAFETY: `&diag` and `buf` are valid.
        if unsafe {
            sift_rs_maint_capacity_blocker(
                &diag,
                recovery_in_progress(),
                mwp,
                buf.as_mut_ptr(),
                buf.len(),
            )
        } > 0
        {
            push(buf.as_ptr())?;
        }
        Ok(())
    });
    n as c_int
}

/* ---- Unified SQL Entrypoint Dispatcher (`sift_rs_maint_sql`) ---- */

fn sql_maint_queue(fc: *mut c_void) -> Result<usize, SiftError> {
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
    let mut ia = SiftPmLeafArgs::default();
    ia.i[0] = 0;
    ia.i[1] = 11;
    ia.i[2] = 28;
    ia.p[0] = fc;
    ia.p[1] = MAINT_STATUS_TYPES.as_ptr().cast_mut().cast();
    leaf_op(5, &mut ia)?;
    // SAFETY: `CMaintRow` is POD.
    let mut rows: Vec<CMaintRow> = vec![unsafe { core::mem::zeroed() }; SIFT_MAINT_SLOTS];
    let mut status = CMaintStatus::default();
    let n = queue_copy(rows.as_mut_ptr(), &mut status);
    let my_db = my_db_id();
    for q in rows.iter().take(n.max(0) as usize) {
        if q.db != my_db {
            continue;
        }
        let mut ma = SiftPmLeafArgs::default();
        ma.i[0] = 6;
        ma.u[1] = u64::from(q.rel);
        ma.u[2] = 0;
        leaf_op(5, &mut ma)?;
        if ma.u[0] == 0 {
            continue;
        }
        let (mut committed, mut idle, mut ended) = (0u64, 0u64, 0u64);
        // SAFETY: `q.tally.outcome` has `SIFT_MAINT_OUTCOMES` elements.
        unsafe {
            sift_rs_maint_tally_summary(
                q.tally.outcome.as_ptr(),
                &mut committed,
                &mut idle,
                &mut ended,
            )
        };
        let mut sa = SiftPmLeafArgs::default();
        sa.i[0] = 8;
        sa.i[1] = i64::from(q.last_sqlstate as i32);
        leaf_op(5, &mut sa)?;
        let sqlst = sa.u[0] as usize as *const c_char;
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
        let mut pa = SiftPmLeafArgs::default();
        pa.i[0] = 1;
        pa.p[0] = fc;
        pa.p[1] = v.as_ptr().cast_mut().cast();
        pa.p[2] = nulls.as_ptr().cast_mut().cast();
        leaf_op(5, &mut pa)?;
    }
    Ok(0)
}

fn sql_maint_history(fc: *mut c_void) -> Result<usize, SiftError> {
    let _ = leaf_q(3, 3usize as *const c_void, ptr::null(), 15);
    let mut args = [0u64; 4];
    let _ = leaf_q(3, fc, args.as_mut_ptr().cast(), 12);
    let filter_rel = if args[1] != 0 { 0 } else { args[2] as u32 };
    let mut ia = SiftPmLeafArgs::default();
    ia.i[0] = 0;
    ia.i[1] = 19;
    ia.i[2] = 19;
    ia.p[0] = fc;
    ia.p[1] = HISTORY_TYPES.as_ptr().cast_mut().cast();
    leaf_op(5, &mut ia)?;
    let m = sift_maint_table();
    if m.is_null() {
        return Ok(0);
    }
    let mut rows = vec![CMaintHistoryEntry::default(); SIFT_MAINT_HISTORY_SLOTS];
    // SAFETY: `m` and `rows` are valid.
    let n = unsafe { sift_rs_maint_history_collect(m, my_db_id(), filter_rel, rows.as_mut_ptr()) };
    for e in rows.iter().take(n.max(0) as usize) {
        let mut ma = SiftPmLeafArgs::default();
        ma.i[0] = 6;
        ma.u[1] = u64::from(e.rel);
        ma.u[2] = 1;
        leaf_op(5, &mut ma)?;
        if ma.u[0] == 0 {
            continue;
        }
        let am_name = if e.am > 0 {
            sift_api_am_name(u32::from(e.am - 1))
        } else {
            let mut aa = SiftPmLeafArgs::default();
            aa.i[0] = 3;
            aa.u[1] = 1;
            aa.u[2] = u64::from(e.rel);
            leaf_op(5, &mut aa)?;
            if aa.u[0] != 0 {
                sift_api_am_name(aa.i[1] as u32)
            } else {
                ptr::null()
            }
        };
        let trig = sift_rs_maint_derived_trigger_name(u32::from(e.trigger));
        let _ = leaf_q(3, 4usize as *const c_void, ptr::null(), 15);
        let mut rbuf: [c_char; 128] = [0; 128];
        // SAFETY: `rbuf` is writable.
        let rlen = unsafe {
            sift_rs_maint_rebuild_reasons(e.rebuild_reasons, rbuf.as_mut_ptr(), rbuf.len())
        };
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
            let mut sa = SiftPmLeafArgs::default();
            sa.i[0] = 8;
            sa.i[1] = i64::from(e.sqlstate as i32);
            leaf_op(5, &mut sa)?;
            v[18] = cstr_datum(sa.u[0] as usize as *const c_char)?;
        }
        let mut pa = SiftPmLeafArgs::default();
        pa.i[0] = 1;
        pa.p[0] = fc;
        pa.p[1] = v.as_ptr().cast_mut().cast();
        pa.p[2] = nulls.as_ptr().cast_mut().cast();
        leaf_op(5, &mut pa)?;
    }
    Ok(0)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_sql(fc: *mut c_void, which: i32) -> usize {
    if which == 8 {
        return super::step_drain_ops::sql_f2_or_f1_maint(fc, c"sift.promote()", false);
    }
    if which == 9 {
        return super::step_drain_ops::sql_f2_or_f1_maint(fc, c"sift.merge()", true);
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
                    return result_row(fc, &v, &nulls).map(|d| {
                        out = d;
                    });
                }
                let mut status = CMaintStatus::default();
                let _ = queue_copy(ptr::null_mut(), &mut status);
                let mut pace = CPacerSnapshot::default();
                // SAFETY: `&mut pace` is writable.
                unsafe { sift_pacer_snapshot(&mut pace) };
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
                result_row(fc, &v, &nulls)?
            }
            2 => {
                // SAFETY: pure permission check.
                if !unsafe { sift_may_read_stats() } {
                    let _ = leaf_q(4, fc, ptr::null(), 13);
                    return Ok(());
                }
                let diag = sift_maint_diag();
                // SAFETY: `&diag` is valid.
                let reason = unsafe { sift_maint_worker_blocker(&diag) };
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
                    return result_row(fc, &v, &nulls).map(|d| {
                        out = d;
                    });
                }
                let m = sift_maint_table();
                let mut obs = CMaintRelObs::default();
                let mut next_run = 0i64;
                if !m.is_null() {
                    // SAFETY: `m`, `obs`, `next_run` are valid.
                    let _ = unsafe {
                        sift_maint_obs_read(m, my_db_id(), relid, &mut obs, &mut next_run)
                    };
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
                result_row(fc, &v, &nulls)?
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
                // SAFETY: pure checks.
                let vm = unsafe { sift_vm_rmgr_active() };
                let tbl = sift_tbl_rmgr_active();
                let v = [
                    usize::from(pre),
                    usize::from(vm && tbl),
                    usize::from(vm),
                    usize::from(tbl),
                    usize::from(pre),
                    usize::from(recovery_in_progress()),
                ];
                result_row(fc, &v, &[false; 6])?
            }
            6 => {
                const RSS_TYPES: [u32; 7] = [INT8OID; 7];
                let mut v = [0usize; 7];
                let mut nulls = [false; 7];
                if !check_stats_row(fc, &RSS_TYPES, c"sift_internal.maint_rss", true, 0)? {
                    nulls.fill(true);
                    return result_row(fc, &v, &nulls).map(|d| {
                        out = d;
                    });
                }
                let m = sift_maint_table();
                if !m.is_null() {
                    let p = fetch_shmem_ptrs(m);
                    for (i, slot) in v.iter_mut().enumerate() {
                        // SAFETY: `p[64..71]` are `m->rss.*` `AtomicU64` counters.
                        *slot = unsafe { (*p[64 + i].cast::<AtomicU64>()).load(Ordering::Relaxed) }
                            as usize;
                    }
                }
                result_row(fc, &v, &nulls)?
            }
            _ => sql_maint_history(fc)?,
        };
        Ok(())
    });
    out
}
