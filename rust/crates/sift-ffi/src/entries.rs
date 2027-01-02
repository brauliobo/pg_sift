//! What PostgreSQL gets from the library, wired from the crates that implement it.

use core::cmp::Ordering;
use sift_pg_base::pg::arg_extreme::{self, AnyDatum};
use sift_pg_base::pg::index_am::{IndexAmHandle, NO_INDEX_AM};
use sift_pg_base::pg::sql_call::SqlText;
use sift_pg_base::pg::{PgError, SqlCall, pg_entry};
use sift_pg_base::sys::pg::IndexAmRoutine;
#[cfg(not(feature = "pg17"))]
use sift_pg_base::sys::pg::{CompareType, InvalidStrategy, StrategyNumber};
use sift_pg_bm25::index_access::{am, build};
use sift_pg_bm25::pg_am::sql_entries as text_sql;
use sift_pg_bm25::planner_maintenance::{exports, exports_plan};

const STRATEGY_KEY_EQUAL: u16 = 3;

const TEXT_INDEX: IndexAmRoutine = IndexAmRoutine {
    amstrategies: STRATEGY_KEY_EQUAL,
    amcanunique: true,
    amcanmulticol: true,
    amcanbuildparallel: true,
    amcaninclude: true,
    amusemaintenanceworkmem: true,
    ambuild: Some(build::sift_ambuild),
    ambuildempty: Some(build::sift_ambuildempty),
    aminsert: Some(exports::sift_aminsert),
    ambulkdelete: Some(exports::sift_ambulkdelete),
    amvacuumcleanup: Some(exports::sift_amvacuumcleanup),
    amcostestimate: Some(exports_plan::sift_amcostestimate),
    amoptions: Some(crate::sys::crt::catalog_callbacks::sift_rs_amoptions),
    ambuildphasename: Some(build::sift_ambuildphasename),
    amvalidate: Some(text_index_validate),
    ambeginscan: Some(am::sift_ambeginscan),
    amrescan: Some(am::sift_amrescan),
    amgettuple: Some(am::sift_amgettuple),
    amgetbitmap: Some(am::sift_amgetbitmap),
    amendscan: Some(am::sift_amendscan),
    #[cfg(not(feature = "pg17"))]
    amtranslatecmptype: Some(text_index_strategy),
    ..NO_INDEX_AM
};

#[pg_entry(sql)]
pub fn sift_handler(_call: SqlCall<'_>) -> Result<IndexAmHandle, PgError> {
    IndexAmHandle::new(&TEXT_INDEX)
}

#[pg_entry(sql)]
pub fn sift_argmax_trans(call: SqlCall<'_>) -> Result<Option<AnyDatum>, PgError> {
    arg_extreme::advance(&call, Ordering::Greater)
}

#[pg_entry(sql)]
pub fn sift_argmin_trans(call: SqlCall<'_>) -> Result<Option<AnyDatum>, PgError> {
    arg_extreme::advance(&call, Ordering::Less)
}

#[pg_entry(sql)]
pub fn sift_argmax_combine(call: SqlCall<'_>) -> Result<Option<AnyDatum>, PgError> {
    arg_extreme::combine(&call, Ordering::Greater)
}

#[pg_entry(sql)]
pub fn sift_argmin_combine(call: SqlCall<'_>) -> Result<Option<AnyDatum>, PgError> {
    arg_extreme::combine(&call, Ordering::Less)
}

#[pg_entry(sql)]
pub fn sift_argext_serial(call: SqlCall<'_>) -> Result<Option<AnyDatum>, PgError> {
    arg_extreme::serialize(&call)
}

#[pg_entry(sql)]
pub fn sift_argext_deserial(call: SqlCall<'_>) -> Result<Option<AnyDatum>, PgError> {
    arg_extreme::deserialize(&call)
}

#[pg_entry(sql)]
pub fn sift_argext_final(call: SqlCall<'_>) -> Result<Option<AnyDatum>, PgError> {
    arg_extreme::finish(&call)
}

#[pg_entry]
fn text_index_validate(_operator_class: u32) -> Result<bool, PgError> {
    Ok(true)
}

#[cfg(not(feature = "pg17"))]
#[pg_entry]
fn text_index_strategy(comparison: CompareType, _family: u32) -> Result<StrategyNumber, PgError> {
    Ok(if comparison == CompareType::COMPARE_EQ { STRATEGY_KEY_EQUAL } else { InvalidStrategy })
}
#[pg_entry(sql)]
pub fn sift_col_rollup_refresh(call: SqlCall<'_>) -> Result<i32, PgError> {
    Ok(sift_pg_f1::leaf::pg_direct::col_rollup_refresh_sql(&call)?)
}
#[pg_entry(sql)]
pub fn sift_col_rollup_counters(call: SqlCall<'_>) -> Result<i64, PgError> {
    Ok(sift_pg_f1::leaf::pg_direct::col_rollup_counters_sql(&call)?)
}
#[pg_entry(sql)]
pub fn sift_col_rollup_queue(call: SqlCall<'_>) -> Result<(), PgError> {
    Ok(sift_pg_f1::leaf::pg_direct::col_rollup_queue_sql(&call)?)
}
#[pg_entry(sql)]
pub fn sift_col_arena_status(call: SqlCall<'_>) -> Result<i64, PgError> {
    Ok(sift_pg_f1::leaf::pg_direct::col_arena_status_sql(&call)?)
}
#[pg_entry(sql)]
pub fn sift_col_stamps(call: SqlCall<'_>) -> Result<(), PgError> {
    Ok(sift_pg_f1::leaf::pg_direct::col_stamps_sql(&call)?)
}
#[pg_entry(sql)]
pub fn sift_col_track_convert(_call: SqlCall<'_>) -> Result<i32, PgError> {
    Ok(sift_pg_f1::leaf::pg_direct::col_track_convert_sql()?)
}
#[pg_entry(sql)]
pub fn sift_col_value_store_drop_unused(_call: SqlCall<'_>) -> Result<(), PgError> {
    Ok(sift_pg_base::guard::call_host(|eb| sift_pg_f1::ks::rel::sift_rs_ks_drop_unused(&mut *eb))?)
}
#[pg_entry(sql)]
pub fn sift_parse_query(call: SqlCall<'_>) -> Result<Option<u64>, PgError> {
    text_sql::parse_query(&call)
}
#[pg_entry(sql)]
pub fn sift_field_query(call: SqlCall<'_>) -> Result<Option<u64>, PgError> {
    text_sql::field_query(&call)
}
#[pg_entry(sql)]
pub fn sift_highlight(call: SqlCall<'_>) -> Result<Option<u64>, PgError> {
    text_sql::highlight(&call)
}
#[pg_entry(sql)]
pub fn sift_match(call: SqlCall<'_>) -> Result<bool, PgError> {
    text_sql::match_text(&call, false)
}
#[pg_entry(sql)]
pub fn sift_match_idx(call: SqlCall<'_>) -> Result<bool, PgError> {
    text_sql::match_text(&call, true)
}
#[pg_entry(sql)]
pub fn sift_match_any(call: SqlCall<'_>) -> Result<bool, PgError> {
    text_sql::match_any(&call)
}
#[pg_entry(sql)]
pub fn sift_key_equal(call: SqlCall<'_>) -> Result<bool, PgError> {
    text_sql::key_equal(&call)
}
#[pg_entry(sql)]
pub fn sift_version(_call: SqlCall<'_>) -> Result<SqlText, PgError> {
    text_sql::version()
}
#[pg_entry(sql)]
pub fn sift_score(call: SqlCall<'_>) -> Result<f32, PgError> {
    text_sql::score(&call, false)
}
#[pg_entry(sql)]
pub fn sift_max_score(call: SqlCall<'_>) -> Result<f32, PgError> {
    text_sql::score(&call, true)
}
#[pg_entry(sql)]
pub fn sift_build_info(call: SqlCall<'_>) -> Result<(), PgError> {
    text_sql::build_info(&call)
}
#[pg_entry(sql)]
pub fn sift_facet_counts(call: SqlCall<'_>) -> Result<(), PgError> {
    text_sql::facet_counts(&call)
}
#[pg_entry(sql)]
pub fn sift_match_support(call: SqlCall<'_>) -> Result<u64, PgError> {
    text_sql::match_support(&call)
}
#[pg_entry(sql)]
pub fn sift_matchsel(call: SqlCall<'_>) -> Result<f64, PgError> {
    text_sql::matchsel(&call)
}
#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_syn_init(call: SqlCall<'_>) -> Result<u64, PgError> {
    text_sql::test_syn_init(&call)
}
#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_syn_lexize(call: SqlCall<'_>) -> Result<u64, PgError> {
    text_sql::test_syn_lexize(&call)
}
#[pg_entry(sql)]
pub fn sift_scope_stats(call: SqlCall<'_>) -> Result<(), PgError> {
    let mut rows = call.rows()?;
    crate::f2::cube::inspect_sql::scope_inspect(call.value::<u32>(0), &mut rows, false).map_err(PgError::from)
}

#[pg_entry(sql)]
pub fn sift_scope_section_sizes(call: SqlCall<'_>) -> Result<(), PgError> {
    let mut rows = call.rows()?;
    crate::f2::cube::inspect_sql::scope_inspect(call.value::<u32>(0), &mut rows, true).map_err(PgError::from)
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_scope_summary(call: SqlCall<'_>) -> Result<sift_pg_base::pg::sql_call::SqlText, PgError> {
    let name_bytes = call.text(0)?.unwrap_or_default();
    let scenario = core::str::from_utf8(&name_bytes)
        .map_err(|_| PgError::from(sift_host::SiftError::invalid("invalid scenario UTF-8")))?;
    let out = crate::f2::cube::test_harness::test_scope_summary(scenario, call.value::<i64>(1))?;
    Ok(sift_pg_base::pg::sql_call::SqlText::new(out.as_bytes())?)
}

#[pg_entry(export)]
pub fn sift_build_worker(
    seg: &sift_pg_base::sys::pg::dsm_segment,
    toc: &sift_pg_base::sys::pg::shm_toc,
) -> Result<(), PgError> {
    Ok(build::build_worker_entry(seg, toc)?)
}
