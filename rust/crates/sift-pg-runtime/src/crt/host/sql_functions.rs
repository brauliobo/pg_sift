//! The SQL functions of the runtime. Each takes its arguments from a [`SqlCall`] and returns its result as a value.

use crate::crt::errctx_extlock::{sift_rs_r3_check_relation, sift_rs_r3_check_validate_max};
use crate::crt::host::leaf::{actions, op_rt};
use crate::crt::host::sql::{MAINTAIN_TYPES, PART_TYPES, SPACE_TYPES, STATUS_TYPES, check_columns};
use crate::crt::host::{misc, prog_sql, prog_sql_emit, prog_sql_rows, sql_inspect};
#[cfg(feature = "testing")]
use crate::crt::host::{par, pg_syms, shm, worker_par};
use crate::csys::sql_api::{
    CPartResult, maintain_status_name, prevent_write, sift_rs_index_format, sift_rs_maintain_exec, sift_rs_parts_exec,
    sift_rs_space_exec, text_datum,
};
use crate::csys::sql_status::{self, ST_NCOLS};
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::guard::call_host;
use sift_pg_base::pg::sql_call::{Row, SetRows, SqlText};
use sift_pg_base::pg::{PgError, SqlCall, pg_entry};

#[pg_entry(sql)]
pub fn sift_in_follow_refresh(_call: SqlCall<'_>) -> Result<bool, PgError> {
    Ok(misc::sift_crt_in_follow_refresh())
}

#[pg_entry(sql)]
pub fn sift_check_raise(call: SqlCall<'_>) -> Result<(), PgError> {
    let (relid, heapallindexed) = (call.value(0), call.value(1));
    Ok(call_host(|err| unsafe { sift_rs_r3_check_relation(ptr::null_mut(), relid, heapallindexed, err) })?)
}

#[pg_entry(sql)]
pub fn sift_verify(call: SqlCall<'_>) -> Result<(), PgError> {
    let (relid, heapallindexed) = (call.value(0), call.value(1));
    Ok(call_host(|err| unsafe { sift_rs_r3_check_relation(ptr::null_mut(), relid, heapallindexed, err) })?)
}

#[pg_entry(sql)]
pub fn sift_may_inspect_sql(call: SqlCall<'_>) -> Result<bool, PgError> {
    Ok(unsafe { sql_inspect::sift_crt_may_inspect_sql(call.value(0), false) }?)
}

#[pg_entry(sql)]
pub fn sift_may_inspect_outer(call: SqlCall<'_>) -> Result<bool, PgError> {
    Ok(unsafe { sql_inspect::sift_crt_may_inspect_sql(call.value(0), true) }?)
}

#[pg_entry(sql)]
pub fn sift_require_owner(call: SqlCall<'_>) -> Result<(), PgError> {
    Ok(unsafe { sql_inspect::sift_crt_require_owner(call.value(0)) }?)
}

#[pg_entry(sql)]
pub fn sift_require_select(call: SqlCall<'_>) -> Result<(), PgError> {
    Ok(unsafe { sql_inspect::sift_crt_require_select(call.value(0)) }?)
}

#[pg_entry(sql)]
pub fn sift_table_options_unapplied(call: SqlCall<'_>) -> Result<bool, PgError> {
    Ok(sql_status::sift_rs_table_options_unapplied(call.value(0))?)
}

#[pg_entry(sql)]
pub fn sift_l0_backlog_due(call: SqlCall<'_>) -> Result<bool, PgError> {
    Ok(sql_status::sift_rs_l0_backlog_due(call.value(0))?)
}

#[pg_entry(sql)]
pub fn sift_derived_lag(call: SqlCall<'_>) -> Result<Option<SqlText>, PgError> {
    Ok(sql_status::sift_rs_derived_lag(call.value(0))?.map(|lag| SqlText::new(lag.to_bytes())).transpose()?)
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_xact_dispatches(_call: SqlCall<'_>) -> Result<i64, PgError> {
    Ok(worker_par::sift_crt_dispatch_count() as i64)
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_plan_work(_call: SqlCall<'_>) -> Result<SqlText, PgError> {
    // SAFETY: only this backend writes its record of the last planner work.
    let w = unsafe { pg_syms::sift_r3_last_work };
    let work = [w.joins, w.specs, w.legs, w.btrees, w.lateral_copies, w.plan_passes].map(|n| n.to_string());
    Ok(SqlText::new(work.join(","))?)
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_progress_frames(call: SqlCall<'_>) -> Result<bool, PgError> {
    Ok(unsafe { prog_sql_rows::sift_crt_test_progress_frames(call.value(0), call.value(1)) }?)
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_f2_epoch_leave(call: SqlCall<'_>) -> Result<(), PgError> {
    Ok(unsafe { shm::sift_crt_test_f2_epoch_leave(call.value(0)) }?)
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_f2_epoch_stats(call: SqlCall<'_>) -> Result<Row, PgError> {
    // SAFETY: the function is declared to return nine `bigint` columns.
    Ok(unsafe { call.row(shm::sift_crt_test_f2_epoch_stats(), [false; 9]) }?)
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_limits(call: SqlCall<'_>) -> Result<(), PgError> {
    Ok(misc::sift_crt_test_limits(&mut call.rows()?)?)
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_par_pool_idle(_call: SqlCall<'_>) -> Result<bool, PgError> {
    Ok(par::sift_crt_test_par_pool_idle())
}

#[pg_entry(sql)]
pub fn sift_resource_usage(call: SqlCall<'_>) -> Result<(), PgError> {
    Ok(prog_sql_emit::sift_crt_resource_usage(&mut call.rows()?)?)
}

#[pg_entry(sql)]
pub fn sift_resource_bounds(call: SqlCall<'_>) -> Result<(), PgError> {
    Ok(prog_sql::sift_crt_resource_bounds(&mut call.rows()?)?)
}

#[pg_entry(sql)]
pub fn sift_progress_rows(call: SqlCall<'_>) -> Result<(), PgError> {
    Ok(prog_sql_rows::sift_crt_progress_rows(&mut call.rows()?)?)
}

#[pg_entry(sql)]
pub fn sift_scope_refresh_as_owner(call: SqlCall<'_>) -> Result<(), PgError> {
    Ok(misc::sift_crt_scope_refresh_as_owner(&call)?)
}

#[pg_entry(sql)]
pub fn sift_check_one(call: SqlCall<'_>) -> Result<(), PgError> {
    let (relid, heapall, max_problems) = (call.value(0), call.value(1), call.value(2));
    sift_rs_r3_check_validate_max(max_problems)?;
    Ok(op_rt::check_one_exec(&mut call.rows()?, relid, heapall, max_problems)?)
}

#[pg_entry(sql)]
pub fn sift_tokenize(call: SqlCall<'_>) -> Result<(), PgError> {
    Ok(actions::tokenize_exec(&call)?)
}

#[pg_entry(sql)]
pub fn sift_index_format(call: SqlCall<'_>) -> Result<Row, PgError> {
    let (values, nulls) = sift_rs_index_format(call.value(0))?;
    // SAFETY: the function is declared to return the four columns of the format.
    Ok(unsafe { call.row(values.map(|value| value as u64), nulls) }?)
}

/// The rows of a function whose columns are checked against what the library writes.
pub(crate) fn checked_rows<'a>(
    call: &'a SqlCall<'_>,
    types: &[u32],
    nmin: usize,
    ncols: usize,
) -> Result<SetRows<'a>, SiftError> {
    let rows = call.rows()?;
    check_columns(&rows.column_types().collect::<Vec<_>>(), types, nmin as i32, ncols as i32)?;
    Ok(rows)
}

#[pg_entry(sql)]
pub fn sift_parts(call: SqlCall<'_>) -> Result<(), PgError> {
    let mut rows = checked_rows(&call, &PART_TYPES, 14, 14)?;
    let mut row = CPartResult { rsi: rows.as_ptr(), v: [0; 14], nulls: [false; 14] };
    Ok(sift_rs_parts_exec(call.value(0), &mut row)?)
}

#[pg_entry(sql)]
pub fn sift_space(call: SqlCall<'_>) -> Result<(), PgError> {
    let mut rows = checked_rows(&call, &SPACE_TYPES, 17, 18)?;
    let (mut values, mut nulls) = ([0; 18], [false; 18]);
    sift_rs_space_exec(call.value(0), &mut values, &mut nulls)?;
    // SAFETY: each value was made for its column.
    Ok(unsafe { rows.put(&values, &nulls) }?)
}

#[pg_entry(sql)]
pub fn sift_maintain(call: SqlCall<'_>) -> Result<(), PgError> {
    prevent_write(c"sift.maintain()")?;
    let mut rows = checked_rows(&call, &MAINTAIN_TYPES, 6, 7)?;
    let res = sift_rs_maintain_exec(call.value(0))?;
    let mut values = [
        usize::from(res.busy),
        res.dead_rows as usize,
        res.promoted as u32 as usize,
        res.merged as u32 as usize,
        res.blocks_before as usize,
        res.blocks_after as usize,
        0,
    ];
    if rows.column_types().len() > 6 {
        values[6] = text_datum(maintain_status_name(res.step, res.busy))?;
    }
    // SAFETY: each value was made for its column.
    Ok(unsafe { rows.put(&values, &[false; 7]) }?)
}

fn status(call: &SqlCall<'_>, with_health: bool) -> Result<(), SiftError> {
    let ncols = ST_NCOLS + usize::from(with_health);
    let nmin = if with_health { ncols } else { 44 };
    let mut rows = checked_rows(call, &STATUS_TYPES, nmin, ncols)?;
    sql_status::sift_rs_status_run(call.arg(0), with_health, &mut rows)
}

#[pg_entry(sql)]
pub fn sift_status(call: SqlCall<'_>) -> Result<(), PgError> {
    Ok(status(&call, false)?)
}

#[pg_entry(sql)]
pub fn sift_status_health(call: SqlCall<'_>) -> Result<(), PgError> {
    Ok(status(&call, true)?)
}
