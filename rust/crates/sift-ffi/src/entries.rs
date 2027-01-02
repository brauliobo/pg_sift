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
pub fn sift_values_handler(_call: SqlCall<'_>) -> Result<u64, PgError> {
    Ok(sift_pg_col::ks_tam::values_handler_datum() as u64)
}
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

#[pg_entry(sql)]
pub fn sift_clear_tier_policy(call: SqlCall<'_>) -> Result<bool, PgError> {
    Ok(sift_pg_f2_storage_maint::storage::tier::policy::sql::sift_rs_tier_sql_clear_policy(call.value::<u32>(0)))
}
#[pg_entry(sql)]
pub fn sift_tier_status(call: SqlCall<'_>) -> Result<(), PgError> {
    let mut rows = call.rows()?;
    sift_pg_f2_storage_maint::storage::tier::policy::sql::sift_rs_tier_sql_status(unsafe { rows.as_ptr().as_mut() });
    Ok(())
}
#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_maint_ring(_call: SqlCall<'_>) -> Result<bool, PgError> {
    Ok(sift_pg_f2_storage::storage::compact::runner::f2cv_deps_pg::test_maint_ring())
}
#[cfg(feature = "testing")]
macro_rules! pdl_sql_tramps {
    ($($name:ident => $id:literal,)*) => {$(
        #[pg_entry(sql)]
        pub fn $name(call: SqlCall<'_>) -> Result<u64, PgError> {
            Ok(unsafe { sift_pg_f2_scope::preagg::pdl::test_sql::sift_rs_pdl_sql(call.host().as_ptr(), $id) })
        }
    )*};
}
#[cfg(feature = "testing")]
pdl_sql_tramps! {
    sift_test_derived_deps_stats => 0,
    sift_test_refresh_bounds => 1,
    sift_test_derived_diag_work => 2,
    sift_test_ledger_work => 3,
    sift_test_derived_v4_state => 4,
    sift_test_derived_v3_state => 5,
    sift_test_derived_baseline => 6,
    sift_test_derived_format => 7,
    sift_test_derived_scope_key_rows => 8,
    sift_test_derived_requests => 9,
    sift_test_derived_list => 10,
    sift_test_derived_list_cubes => 11,
    sift_test_derived_list_payloads => 12,
    sift_test_entity_batches => 13,
    sift_test_f2_preagg_refresh_stats => 14,
    sift_test_f2_preagg_build_stats => 15,
    sift_test_f2_preagg_dir_stats => 16,
    sift_test_f2_preagg_contrib_stats => 17,
    sift_test_f2_preagg_storage_breakdown => 18,
    sift_test_f2_preagg_soa_stats => 19,
    sift_test_f2_preagg_soa_info => 20,
    sift_test_f2_lookup_plan_stats => 21,
    sift_test_f2_preagg_contrib_tree_state => 22,
    sift_test_f2_derived_granule_coverage => 23,
    sift_test_preagg_v2_check => 24,
    sift_test_f2_preagg => 25,
    sift_test_f2_preagg_index => 26,
    sift_test_f2_preagg_excl => 27,
    sift_test_f2_candidates => 28,
    sift_test_f2_compact => 29,
    sift_test_f2_compact_racing => 30,
    sift_test_f2_plan => 31,
    sift_test_f2_tstride => 32,
    sift_test_f2_part_bytes => 33,
    sift_test_f2_part_digest => 34,
    sift_test_f2_order => 35,
}

#[pg_entry(sql)]
pub fn sift_index_size_breakdown(call: SqlCall<'_>) -> Result<(), PgError> {
    sift_pg_f2_storage::storage::root::maint::inspect::inspect_breakdown(
        call.host(),
        call.value::<u32>(0),
        call.value::<bool>(1),
    )
    .map_err(PgError::from)
}

#[pg_entry(sql)]
pub fn sift_shrink_detail(call: SqlCall<'_>) -> Result<Option<u64>, PgError> {
    sift_pg_f2_storage::storage::root::maint::inspect::inspect_shrink_detail(call.host(), call.value::<u32>(0))
        .map_err(PgError::from)
}

#[pg_entry(sql)]
pub fn sift_col_granules(call: SqlCall<'_>) -> Result<(), PgError> {
    sift_pg_f2_storage::storage::root::maint::inspect::inspect_granules(call.host(), call.value::<u32>(0))
        .map_err(PgError::from)
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_f2_tid_indexes(_call: SqlCall<'_>) -> Result<i32, PgError> {
    Ok(sift_pg_f2_storage::storage::root::scan::locate::sift_f2s3_loc_cache_count_rs())
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_f2_probe_stats(call: SqlCall<'_>) -> Result<u64, PgError> {
    sift_pg_f2_storage::storage::root::dml::test_stats_sql(call.host(), 0, call.value::<bool>(0)).map_err(PgError::from)
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_f2_vac_stats(call: SqlCall<'_>) -> Result<u64, PgError> {
    sift_pg_f2_storage::storage::root::dml::test_stats_sql(call.host(), 1, call.value::<bool>(0)).map_err(PgError::from)
}

#[pg_entry(export)]
pub fn sift_merge_worker(
    seg: &sift_pg_base::sys::pg::dsm_segment,
    toc: &sift_pg_base::sys::pg::shm_toc,
) -> Result<(), PgError> {
    Ok(sift_pg_bm25::planner_maintenance::merge_ranges::merge_worker_entry(seg, toc)?)
}

macro_rules! bm25_sql_entries {
    ($($(#[$m:meta])* $name:ident => $id:expr;)*) => {
        $(
            $(#[$m])*
            #[pg_entry(sql)]
            pub fn $name(call: SqlCall<'_>) -> Result<Option<u64>, PgError> {
                sift_pg_bm25::pg_am::bm25_sql_call($id, &call)
            }
        )*
    };
}

bm25_sql_entries! {
    sift_segments => 4;
    sift_index_info => 5;
    sift_worker_state_dir => 6;
    sift_worker_history_dir => 7;
    sift_segment_postings => 8;
    #[cfg(feature = "testing")] sift_test_wbuf_walk_calls => 1;
    #[cfg(feature = "testing")] sift_test_merge_work => 2;
    #[cfg(feature = "testing")] sift_test_merge_claim => 3;
    #[cfg(feature = "testing")] sift_test_wbuf_legacy_summary => 10;
    #[cfg(feature = "testing")] sift_test_postings => 11;
    #[cfg(feature = "testing")] sift_test_segment_parts => 12;
    #[cfg(feature = "testing")] sift_test_attr_dump => 13;
    #[cfg(feature = "testing")] sift_test_segment_formats => 14;
    #[cfg(feature = "testing")] sift_test_bm25_upgrade_format => 15;
    #[cfg(feature = "testing")] sift_test_blob_check => 16;
    #[cfg(feature = "testing")] sift_test_term_blob => 17;
    #[cfg(feature = "testing")] sift_test_blob_read => 18;
    #[cfg(feature = "testing")] sift_test_posblk => 19;
    #[cfg(feature = "testing")] sift_test_bridge_search => 20;
    #[cfg(feature = "testing")] sift_test_read_stats => 21;
    #[cfg(feature = "testing")] sift_test_wbuf_reads => 22;
    #[cfg(feature = "testing")] sift_test_bm25_wbuf_seal => 23;
}
#[pg_entry(sql)]
pub fn sift_col_repair(call: SqlCall<'_>) -> Result<i64, PgError> {
    let mut out = 0usize;
    sift_pg_base::guard::call_host(|eb| sift_pg_f1::maint::ops::sift_rs_col_maint_sql(3, call.host(), &mut out, eb))?;
    Ok(out as i64)
}
#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_col_drop_stats(call: SqlCall<'_>) -> Result<i64, PgError> {
    Ok(sift_pg_f1::leaf::pg_track::test_col_drop_stats_sql(call.host())? as i64)
}
