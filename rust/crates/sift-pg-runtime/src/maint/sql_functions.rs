//! The maintenance functions of SQL.

use super::inspect_sql::{cstr_datum, sift_maint_worker_blocker, text_datum};
use super::pace_crash::sift_maint_standby_blocks_tail;
use super::pacer::{CPacerSnapshot, sift_pacer_snapshot};
use super::runtime::{sift_maint_blocker_reason, sift_maint_diag, sift_maint_table};
use super::step_drain_ops::{ops_of_oid, sift_mops_sql_merge, sift_mops_sql_promote};
use super::{
    SIFT_MAINT_MODE_DYNAMIC, SIFT_SKIP_NONE, SIFT_SKIP_STANDBY_STREAM, maintenance_reads, my_db_id, pg,
    recovery_in_progress, sift_may_read_stats, sift_vm_rmgr_active,
};
use crate::abi::consts::REGCLASSOID;
use crate::crt::host::sql::check_columns;
use crate::crt::host::sql_functions::checked_rows;
use crate::csys::sql_api::{sift_api_am_name, sift_api_shrink_blocked_by, sift_rs_maintain_f2};
use crate::table::am::wal::sift_tbl_rmgr_active;
use core::ffi::CStr;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::HostMaintOps;
use sift_abi::pg::{BOOLOID, INT4OID, INT8OID, OIDOID, TEXTOID, TIMESTAMPTZOID};
use sift_host::SiftError;
use sift_maint::sched::observe::CMaintRelObs;
use sift_maint::sched::request::{CMaintStatus, job_name, phase_name};
use sift_maint::sched::view::{outcome_name, skip_name};
use sift_pg_agg_plan_cold::plan::maint::inspect::{
    sift_rs_maint_derived_trigger_name, sift_rs_maint_pacer_mode_name, sift_rs_maint_pool_name,
    sift_rs_maint_rebuild_reasons,
};
use sift_pg_agg_plan_cold::plan::maint::orch_ext::sift_maint_launcher_preloaded;
use sift_pg_base::pg::sql_call::{Row, SqlText};
use sift_pg_base::pg::{PgError, SqlCall, pg_entry, pg_try_call};

const SIFT_MHIST_MANUAL: u8 = 1;
const SIFT_MHIST_HAS_BLOCKS: u8 = 2;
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
const OBS_TYPES: [u32; 11] =
    [INT8OID, INT8OID, INT8OID, INT8OID, INT8OID, INT8OID, TEXTOID, TIMESTAMPTZOID, INT8OID, INT8OID, INT8OID];

unsafe extern "C" {
    static sift_maint_col_ops: HostMaintOps;
}

fn sql_state_datum(code: u32) -> Result<usize, SiftError> {
    // SAFETY: it formats any error code into a static buffer.
    let state =
        unsafe { pg_try_call(|| sift_pg_agg_plan_cold::plan::quarantine::pg_entry::unpack_sql_state(code as i32)) }?;
    cstr_datum(state)
}

/// Fails unless the declared row of this function has these columns.
fn check_row(call: &SqlCall<'_>, types: &[u32]) -> Result<(), SiftError> {
    check_columns(&call.row_column_types()?, types, types.len() as i32, types.len() as i32)
}

/// The row of `values`, each made for its column.
fn row<const N: usize>(call: &SqlCall<'_>, values: [usize; N], nulls: [bool; N]) -> Result<Row, SiftError> {
    // SAFETY: the declared row was checked against these columns.
    unsafe { call.row(values.map(|value| value as u64), nulls) }
}

fn may_read_stats() -> bool {
    // SAFETY: it reads the role of the session, inside its transaction.
    unsafe { sift_may_read_stats() }
}

#[pg_entry(sql)]
pub fn sift_maint_queue(call: SqlCall<'_>) -> Result<(), PgError> {
    let mut rows = checked_rows(&call, &MAINT_STATUS_TYPES, 11, 28)?;
    // SAFETY: the values of each row are made for their columns.
    unsafe {
        let tickets = sift_maint_table().map_or_else(Vec::new, |table| table.snapshot().0);
        let my_db = my_db_id();
        for q in &tickets {
            if q.db != my_db {
                continue;
            }
            if !pg::may_inspect_rel(q.rel, false)? {
                continue;
            }
            let ended: u64 = q.tally.outcome.iter().map(|&n| u64::from(n)).sum();
            let committed = u64::from(q.tally.outcome[0]) + u64::from(q.tally.outcome[1]);
            let idle = ended - committed;
            let v: [usize; 28] = [
                q.pid as isize as usize,
                q.rel as usize,
                q.part_id as usize,
                text_datum(job_name(q.kind))?,
                text_datum(phase_name(q.phase))?,
                q.priority as isize as usize,
                q.done as usize,
                q.total as usize,
                q.bytes_written as usize,
                q.started_at as usize,
                usize::from(q.queued),
                text_datum(skip_name(q.last_skip))?,
                sql_state_datum(q.last_sqlstate)?,
                q.live.wal_bytes as usize,
                q.live.object_bytes as usize,
                text_datum(sift_rs_maint_pool_name(q.pid, q.live.pool, q.tier))?,
                q.live.aux_workers as isize as usize,
                q.not_before as usize,
                text_datum(skip_name(q.blocker))?,
                q.blocked_until as usize,
                q.first_due as usize,
                q.tally.claims as usize,
                committed as usize,
                idle as usize,
                q.tally.coalesced as usize,
                q.tally.reruns as usize,
                text_datum(outcome_name(u32::from(q.tally.last)))?,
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
            rows.put(&v, &nulls)?;
        }
    }
    Ok(())
}

#[pg_entry(sql)]
pub fn sift_maint_history(call: SqlCall<'_>) -> Result<(), PgError> {
    let _ = maintenance_reads::resource_id(3);
    let filter_rel: u32 = call.value(0);
    let mut rows = checked_rows(&call, &HISTORY_TYPES, 19, 19)?;
    // SAFETY: the values of each row are made for their columns.
    unsafe {
        let Some(table) = sift_maint_table() else { return Ok(()) };
        let steps = table.read().history(my_db_id(), Some(filter_rel).filter(|&rel| rel != 0));
        for e in &steps {
            if !pg::may_inspect_rel(e.rel, true)? {
                continue;
            }
            let am_name = if e.am > 0 {
                sift_api_am_name(u32::from(e.am - 1))
            } else {
                let (ok, am) = pg::api_am_by_oid(true, e.rel)?;
                if ok { sift_api_am_name(am as u32) } else { ptr::null() }
            };
            let trig = sift_rs_maint_derived_trigger_name(u32::from(e.trigger));
            let _ = maintenance_reads::resource_id(4);
            let mut rbuf = [0u8; 128];
            let rlen = sift_rs_maint_rebuild_reasons(e.rebuild_reasons, &mut rbuf);
            let shrink_skip = sift_api_shrink_blocked_by(e.shrink_blocked);
            let mut v = [0usize; 19];
            let mut nulls = [false; 19];
            v[0] = e.rel as usize;
            nulls[1] = am_name.is_null();
            if !am_name.is_null() {
                v[1] = cstr_datum(am_name)?;
            }
            let job_p = if (e.flags & SIFT_MHIST_MANUAL) != 0 { c"maintain" } else { job_name(u32::from(e.kind)) };
            v[2] = text_datum(job_p)?;
            v[3] = text_datum(outcome_name(u32::from(e.step)))?;
            nulls[4] = trig.is_none();
            if let Some(t) = trig {
                v[4] = text_datum(t)?;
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
                v[16] = cstr_datum(rbuf.as_ptr().cast())?;
            }
            nulls[17] = shrink_skip.is_null();
            if !shrink_skip.is_null() {
                v[17] = cstr_datum(shrink_skip)?;
            }
            nulls[18] = e.sqlstate == 0;
            if e.sqlstate != 0 {
                v[18] = sql_state_datum(e.sqlstate)?;
            }
            rows.put(&v, &nulls)?;
        }
    }
    Ok(())
}

#[pg_entry(sql)]
pub fn sift_maint_pacer(call: SqlCall<'_>) -> Result<Row, PgError> {
    const PACER_TYPES: [u32; 5] = [INT4OID, INT4OID, TEXTOID, INT4OID, INT4OID];
    check_row(&call, &PACER_TYPES)?;
    if !may_read_stats() {
        return Ok(row(&call, [0; 5], [true; 5])?);
    }
    let status = sift_maint_table().map_or_else(CMaintStatus::default, |table| table.status());
    let mut pace = CPacerSnapshot::default();
    // SAFETY: the record is this function's own.
    unsafe { sift_pacer_snapshot(&mut pace) };
    let diag = sift_maint_diag();
    let effective_max = if diag.mode >= SIFT_MAINT_MODE_DYNAMIC { diag.effective_max as isize as usize } else { 0 };
    let values = [
        status.workers_active as usize,
        effective_max,
        text_datum(sift_rs_maint_pacer_mode_name(pace.mode))?,
        pace.delay_ms as isize as usize,
        pace.active_oltp as usize,
    ];
    Ok(row(&call, values, [false; 5])?)
}

#[pg_entry(sql)]
pub fn sift_maint_worker_blocker_sql(_call: SqlCall<'_>) -> Result<Option<SqlText>, PgError> {
    if !may_read_stats() {
        return Ok(None);
    }
    let reason = sift_maint_worker_blocker(&sift_maint_diag());
    Ok(reason.map(|reason| SqlText::new(reason.to_bytes())).transpose()?)
}

#[pg_entry(sql)]
pub fn sift_maint_blocker(_call: SqlCall<'_>) -> Result<Option<SqlText>, PgError> {
    let standby = || sift_maint_standby_blocks_tail().then(|| skip_name(SIFT_SKIP_STANDBY_STREAM));
    let blocker = sift_maint_blocker_reason().or_else(standby);
    Ok(blocker.map(|blocker| SqlText::new(blocker.to_bytes())).transpose()?)
}

#[pg_entry(sql)]
pub fn sift_rel_observability(call: SqlCall<'_>) -> Result<Row, PgError> {
    let _ = maintenance_reads::resource_id(2);
    let relid = call.value(0);
    check_row(&call, &OBS_TYPES)?;
    // SAFETY: it takes any object id.
    if !unsafe { pg::may_inspect_rel(relid, false) }? {
        return Ok(row(&call, [0; 11], [true; 11])?);
    }
    let _ = maintenance_reads::resource_id(1);
    let (obs, next_run) = sift_maint_table().map_or((CMaintRelObs::default(), 0), |table| {
        let queue = table.read();
        let _ = maintenance_reads::resource_id(0);
        let obs = queue.rel_obs(my_db_id(), relid).copied().unwrap_or_default();
        (obs, queue.next_run(my_db_id(), relid).unwrap_or(0))
    });
    let trigger = sift_rs_maint_derived_trigger_name(u32::from(obs.last_trigger));
    let values = [
        obs.runs as usize,
        obs.total_bytes_written as usize,
        obs.last_bytes_written as usize,
        obs.total_ms as usize,
        obs.reused_batches as usize,
        obs.rebuilt_batches as usize,
        trigger.map(text_datum).transpose()?.unwrap_or(0),
        next_run as usize,
        obs.preagg_scans as usize,
        obs.delta_rows_overlaid as usize,
        obs.base_fallbacks as usize,
    ];
    let mut nulls = [false; 11];
    (nulls[6], nulls[7]) = (trigger.is_none(), next_run == 0);
    Ok(row(&call, values, nulls)?)
}

#[pg_entry(sql)]
pub fn sift_runtime_capabilities(call: SqlCall<'_>) -> Result<Row, PgError> {
    check_row(&call, &[BOOLOID; 6])?;
    let pre = sift_maint_launcher_preloaded();
    // SAFETY: it reads the resource managers that are registered.
    let (vm, tbl) = (unsafe { sift_vm_rmgr_active() }, sift_tbl_rmgr_active());
    let values = [
        usize::from(pre),
        usize::from(vm && tbl),
        usize::from(vm),
        usize::from(tbl),
        usize::from(pre),
        usize::from(recovery_in_progress()),
    ];
    Ok(row(&call, values, [false; 6])?)
}

#[pg_entry(sql)]
pub fn sift_maint_rss(call: SqlCall<'_>) -> Result<Row, PgError> {
    check_row(&call, &[INT8OID; 7])?;
    if !may_read_stats() {
        return Ok(row(&call, [0; 7], [true; 7])?);
    }
    let values = sift_maint_table()
        .map_or([0; 7], |table| table.counters().rss.all().map(|n| n.load(Ordering::Relaxed) as usize));
    Ok(row(&call, values, [false; 7])?)
}

/// `sift.promote()` and `sift.merge()` for an index of either format.
fn maintain(call: &SqlCall<'_>, label: &'static CStr, is_merge: bool) -> Result<i32, SiftError> {
    let oid = call.value(0);
    let force = is_merge && call.value(1);
    // SAFETY: the label ends with a zero byte, and an error of PostgreSQL is caught here.
    if let Some((promoted, merged)) = unsafe { pg_try_call(|| sift_rs_maintain_f2(oid, &label, force)) }?? {
        return Ok(if is_merge { merged } else { promoted });
    }
    let ops = ops_of_oid(oid)?;
    if is_merge { sift_mops_sql_merge(ops, call) } else { sift_mops_sql_promote(ops, call) }
}

#[pg_entry(sql)]
pub fn sift_promote(call: SqlCall<'_>) -> Result<i32, PgError> {
    Ok(maintain(&call, c"sift.promote()", false)?)
}

#[pg_entry(sql)]
pub fn sift_merge(call: SqlCall<'_>) -> Result<i32, PgError> {
    Ok(maintain(&call, c"sift.merge()", true)?)
}

#[pg_entry(sql)]
pub fn sift_col_promote(call: SqlCall<'_>) -> Result<i32, PgError> {
    // SAFETY: C defines the table once and never writes it.
    Ok(sift_mops_sql_promote(unsafe { &sift_maint_col_ops }, &call)?)
}

#[pg_entry(sql)]
pub fn sift_col_merge(call: SqlCall<'_>) -> Result<i32, PgError> {
    // SAFETY: C defines the table once and never writes it.
    Ok(sift_mops_sql_merge(unsafe { &sift_maint_col_ops }, &call)?)
}
