//! The engine services `sift-pg-bm25` calls, bound to their implementations in this crate.

use sift_pg_bm25::bm25_host::{Bm25Host, register_host};

static TABLE: Bm25Host = Bm25Host {
    #[cfg(feature = "host-pg")]
    sift_agg_asof_paths: crate::agg2_planner_ffi::join_asof_exec_ffi::sift_agg_asof_paths,
    #[cfg(feature = "host-pg")]
    sift_agg_path_has_sift_op:
        crate::agg2_planner_ffi::join_batch_agg_ffi::sift_agg_path_has_sift_op,
    #[cfg(feature = "host-pg")]
    sift_agg_adaptive_branch: crate::agg::plan::cte::exports::sift_agg_adaptive_branch,
    #[cfg(feature = "host-pg")]
    sift_agg_semi_paths: crate::agg::plan::pb::exports::part2::sift_agg_semi_paths,
    #[cfg(feature = "host-pg")]
    sift_agg_refuse: crate::agg::plan::pb::exports::sift_agg_refuse,
    #[cfg(feature = "host-pg")]
    sift_agg_rel_paths: crate::agg::plan::pb::exports::sift_agg_rel_paths,
    #[cfg(feature = "host-pg")]
    sift_agg_subquery_ordered:
        crate::agg_plan_pl_rest_ffi::pg_hooks_tail::sift_agg_subquery_ordered,
    #[cfg(feature = "host-pg")]
    sift_agg_upper_paths: crate::agg_plan_pl_rest_ffi::plan_core::sift_agg_upper_paths,
    #[cfg(feature = "host-pg")]
    sift_strip_relabel: crate::agg_pwt_ffi::inline_helpers::sift_strip_relabel,
    #[cfg(feature = "host-pg")]
    sift_lane_init_page: crate::f1::lane::lane::sift_lane_init_page,
    #[cfg(feature = "host-pg")]
    sift_live2_bounds_header: crate::f1::lane::live2::sift_live2_bounds_header,
    #[cfg(feature = "host-pg")]
    sift_live2_bounds_read: crate::f1::lane::live2::sift_live2_bounds_read,
    #[cfg(feature = "host-pg")]
    sift_live2_clear: crate::f1::lane::live2::sift_live2_clear,
    #[cfg(feature = "host-pg")]
    sift_live2_dead: crate::f1::lane::live2::sift_live2_dead,
    #[cfg(feature = "host-pg")]
    sift_live2_dead_all: crate::f1::lane::live2::sift_live2_dead_all,
    #[cfg(feature = "host-pg")]
    sift_live2_dead_fields: crate::f1::lane::live2::sift_live2_dead_fields,
    #[cfg(feature = "host-pg")]
    sift_live2_dirty: crate::f1::lane::live2::sift_live2_dirty,
    #[cfg(feature = "host-pg")]
    sift_live2_header: crate::f1::lane::live2::sift_live2_header,
    #[cfg(feature = "host-pg")]
    sift_live2_region: crate::f1::lane::live2::sift_live2_region,
    #[cfg(feature = "host-pg")]
    sift_live2_set_bounds: crate::f1::lane::live2::sift_live2_set_bounds,
    #[cfg(feature = "host-pg")]
    sift_live2_set_dead: crate::f1::lane::live2::sift_live2_set_dead,
    #[cfg(feature = "host-pg")]
    sift_live2_write: crate::f1::lane::live2::sift_live2_write,
    #[cfg(feature = "host-pg")]
    sift_live_clear: crate::f1::lane::live2::sift_live_clear,
    #[cfg(feature = "host-pg")]
    sift_live_copy: crate::f1::lane::live2::sift_live_copy,
    #[cfg(feature = "host-pg")]
    sift_live_dirty: crate::f1::lane::live2::sift_live_dirty,
    #[cfg(feature = "host-pg")]
    sift_live_ndead: crate::f1::lane::live2::sift_live_ndead,
    #[cfg(feature = "host-pg")]
    sift_live_write: crate::f1::lane::live::sift_live_write,
    #[cfg(feature = "host-pg")]
    sift_seg_mark_dirty: crate::f1::lane::live::sift_seg_mark_dirty,
    #[cfg(feature = "host-pg")]
    sift_seg_read_header: crate::f1::lane::live::sift_seg_read_header,
    #[cfg(feature = "host-pg")]
    sift_lane_link: crate::f1::lane::write::sift_lane_link,
    #[cfg(feature = "host-pg")]
    sift_lane_lock_tail: crate::f1::lane::write::sift_lane_lock_tail,
    #[cfg(feature = "host-pg")]
    raise_ereport: crate::f1::store::host::raise_ereport,
    #[cfg(feature = "host-pg")]
    sift_dir_copy: crate::f1::store::store_abi2::sift_dir_copy,
    #[cfg(feature = "host-pg")]
    sift_dir_free: crate::f1::store::store_abi2::sift_dir_free,
    #[cfg(feature = "host-pg")]
    sift_store_free_stats: crate::f1::store::store_abi2::sift_store_free_stats,
    #[cfg(feature = "host-pg")]
    sift_store_meta_has_flag: crate::f1::store::store_abi2::sift_store_meta_has_flag,
    #[cfg(feature = "host-pg")]
    sift_dir_read: crate::f1::store::store_abi::sift_dir_read,
    #[cfg(feature = "host-pg")]
    sift_dir_version: crate::f1::store::store_abi::sift_dir_version,
    #[cfg(feature = "host-pg")]
    sift_dir_corpus_stats: crate::f1::store::store_entry::sift_dir_corpus_stats,
    #[cfg(feature = "host-pg")]
    sift_dir_read_memo: crate::f1::store::store_entry::sift_dir_read_memo,
    #[cfg(feature = "host-pg")]
    sift_recycle: crate::f1::store::store_entry::sift_recycle,
    #[cfg(feature = "host-pg")]
    sift_store_meta_upgrade_bm25_f21:
        crate::f1::store::store_entry::sift_store_meta_upgrade_bm25_f21,
    #[cfg(feature = "host-pg")]
    sift_store_new_gen: crate::f1::store::store_entry::sift_store_new_gen,
    #[cfg(feature = "host-pg")]
    sift_lane_extents: crate::f1::tomb::entry::sift_lane_extents,
    #[cfg(feature = "host-pg")]
    sift_lane_flag_sealed: crate::f1::tomb::entry::sift_lane_flag_sealed,
    #[cfg(feature = "host-pg")]
    sift_lane_refresh: crate::f1::tomb::entry::sift_lane_refresh,
    #[cfg(feature = "host-pg")]
    sift_lane_rotate_ex: crate::f1::tomb::entry::sift_lane_rotate_ex,
    #[cfg(feature = "host-pg")]
    sift_lane_seal_ex: crate::f1::tomb::entry::sift_lane_seal_ex,
    #[cfg(feature = "host-pg")]
    sift_lane_verify: crate::f1::tomb::entry::sift_lane_verify,
    #[cfg(feature = "host-pg")]
    sift_agg_fetch_cost: crate::flip6_planner::pb::read::sift_agg_fetch_cost,
    #[cfg(feature = "host-pg")]
    sift_agg_refuse_enter_level: crate::flip6_planner::pb::refuse::sift_agg_refuse_enter_level,
    #[cfg(feature = "host-pg")]
    sift_agg_refuse_leave_level: crate::flip6_planner::pb::refuse::sift_agg_refuse_leave_level,
    #[cfg(feature = "host-pg")]
    sift_agg_live_outer_paths: crate::ile_ffi::util::sift_agg_live_outer_paths,
    #[cfg(feature = "host-pg")]
    sift_agg_live_upper_paths: crate::ile_ffi::util::sift_agg_live_upper_paths,
    #[cfg(feature = "host-pg")]
    sift_index_quarantined: crate::r3_ajsp_ffi::maint_quar_entry_ffi::sift_index_quarantined,
    #[cfg(feature = "host-pg")]
    sift_maint_inputs: crate::r3_ajsp_ffi::maint_quar_entry_ffi::sift_maint_inputs,
    #[cfg(feature = "host-pg")]
    sift_quarantine_cost: crate::r3_ajsp_ffi::maint_quar_entry_ffi::sift_quarantine_cost,
    #[cfg(feature = "host-pg")]
    sift_quarantine_stopped: crate::r3_ajsp_ffi::maint_quar_entry_ffi::sift_quarantine_stopped,
    #[cfg(feature = "host-pg")]
    sift_index_known_out: crate::r3_ajsp_ffi::quar_orch::sift_index_known_out,
    #[cfg(feature = "host-pg")]
    sift_damage_caught: crate::r3_ajsp_ffi::quar_pg_ops::sift_damage_caught,
    #[cfg(feature = "host-pg")]
    sift_quarantine_net: crate::r3_ajsp_ffi::quar_pg_ops::sift_quarantine_net,
    #[cfg(feature = "host-pg")]
    sift_quarantine_require: crate::r3_ajsp_ffi::quar_pg_ops::sift_quarantine_require,
    #[cfg(feature = "host-pg")]
    sift_agg_window_finish_tlist: crate::r3_apv_ffi::core_a::misc::sift_agg_window_finish_tlist,
    #[cfg(feature = "host-pg")]
    sift_uniq_persist_stats: crate::r3_f2_gp_ffi::uniq_ffi::persist::sift_uniq_persist_stats,
    #[cfg(feature = "host-pg")]
    sift_cache_tick: crate::sys::crt::cachebudget_evict::sift_cache_tick,
    #[cfg(feature = "host-pg")]
    sift_cache_delete_context: crate::sys::crt::cachebudget_ops::sift_cache_delete_context,
    #[cfg(feature = "host-pg")]
    sift_xact_touch: crate::sys::crt::dispatch::sift_xact_touch,
    #[cfg(feature = "host-pg")]
    sift_errctx_pop: crate::sys::crt::errctx_extlock::sift_errctx_pop,
    #[cfg(feature = "host-pg")]
    sift_errctx_push: crate::sys::crt::errctx_extlock::sift_errctx_push,
    #[cfg(feature = "host-pg")]
    sift_explain_begin: crate::sys::crt::explain_json::sift_explain_begin,
    #[cfg(feature = "host-pg")]
    sift_explain_end: crate::sys::crt::explain_json::sift_explain_end,
    #[cfg(feature = "host-pg")]
    sift_explain_int: crate::sys::crt::explain_json::sift_explain_int,
    #[cfg(feature = "host-pg")]
    sift_cache_adopt: crate::sys::crt::host::cache_prog::sift_cache_adopt,
    #[cfg(feature = "host-pg")]
    sift_cache_commit: crate::sys::crt::host::cache_prog::sift_cache_commit,
    #[cfg(feature = "host-pg")]
    sift_cache_create_context: crate::sys::crt::host::cache_prog::sift_cache_create_context,
    #[cfg(feature = "host-pg")]
    sift_cache_create_context_in: crate::sys::crt::host::cache_prog::sift_cache_create_context_in,
    #[cfg(feature = "host-pg")]
    sift_cache_free: crate::sys::crt::host::cache_prog::sift_cache_free,
    #[cfg(feature = "host-pg")]
    sift_cache_room: crate::sys::crt::host::cache_prog::sift_cache_room,
    #[cfg(feature = "host-pg")]
    sift_cache_total_bytes: crate::sys::crt::host::cache_prog::sift_cache_total_bytes,
    #[cfg(feature = "host-pg")]
    sift_meta_peek_format: crate::sys::crt::host::io_meta::sift_meta_peek_format,
    #[cfg(feature = "host-pg")]
    sift_store_verify: crate::sys::crt::host::io_meta::sift_store_verify,
    #[cfg(feature = "host-pg")]
    sift_sr_get: crate::sys::crt::host::io_reader::sift_sr_get,
    #[cfg(feature = "host-pg")]
    sift_sr_init: crate::sys::crt::host::io_reader::sift_sr_init,
    #[cfg(feature = "host-pg")]
    sift_sr_prefetch_multi: crate::sys::crt::host::io_reader::sift_sr_prefetch_multi,
    #[cfg(feature = "host-pg")]
    sift_store_init_meta: crate::sys::crt::host::io_stream::sift_store_init_meta,
    #[cfg(feature = "host-pg")]
    sift_sw_begin: crate::sys::crt::host::io_stream::sift_sw_begin,
    #[cfg(feature = "host-pg")]
    sift_sw_begin_emit: crate::sys::crt::host::io_stream::sift_sw_begin_emit,
    #[cfg(feature = "host-pg")]
    sift_sw_begin_spool: crate::sys::crt::host::io_stream::sift_sw_begin_spool,
    #[cfg(feature = "host-pg")]
    sift_sw_finish: crate::sys::crt::host::io_stream::sift_sw_finish,
    #[cfg(feature = "host-pg")]
    sift_sw_write: crate::sys::crt::host::io_stream::sift_sw_write,
    #[cfg(feature = "host-pg")]
    sift_wt_abort: crate::sys::crt::host::io_stream::sift_wt_abort,
    #[cfg(feature = "host-pg")]
    sift_wt_begin: crate::sys::crt::host::io_stream::sift_wt_begin,
    #[cfg(feature = "host-pg")]
    sift_wt_bm25_f21: crate::sys::crt::host::io_stream::sift_wt_bm25_f21,
    #[cfg(feature = "host-pg")]
    sift_wt_bulk_pages: crate::sys::crt::host::io_stream::sift_wt_bulk_pages,
    #[cfg(feature = "host-pg")]
    sift_wt_charge: crate::sys::crt::host::io_stream::sift_wt_charge,
    #[cfg(feature = "host-pg")]
    sift_wt_expect: crate::sys::crt::host::io_stream::sift_wt_expect,
    #[cfg(feature = "host-pg")]
    sift_wt_finish: crate::sys::crt::host::io_stream::sift_wt_finish,
    #[cfg(feature = "host-pg")]
    sift_wt_index: crate::sys::crt::host::io_stream::sift_wt_index,
    #[cfg(feature = "host-pg")]
    sift_wt_pace_worker: crate::sys::crt::host::io_stream::sift_wt_pace_worker,
    #[cfg(feature = "host-pg")]
    sift_explain_index: crate::sys::crt::host::misc_host::sift_explain_index,
    #[cfg(feature = "host-pg")]
    sift_col_is_index: crate::sys::crt::host::pg_syms::sift_col_is_index,
    #[cfg(feature = "host-pg")]
    sift_db_has_extension: crate::sys::crt::host::pg_syms::sift_db_has_extension,
    #[cfg(feature = "host-pg")]
    sift_mem_allocset_create: crate::sys::crt::host::runtime_ext::sift_mem_allocset_create,
    #[cfg(feature = "host-pg")]
    sift_subxact_must_rethrow: crate::sys::crt::host::runtime_ext::sift_subxact_must_rethrow,
    #[cfg(feature = "host-pg")]
    sift_subxact_rethrow: crate::sys::crt::host::runtime_ext::sift_subxact_rethrow,
    #[cfg(feature = "host-pg")]
    sift_analyzer_config_lookup_index:
        crate::sys::crt::host::sql_misc::sift_analyzer_config_lookup_index,
    #[cfg(feature = "host-pg")]
    sift_facet_recheck_verify: crate::sys::crt::host::sql_misc::sift_facet_recheck_verify,
    #[cfg(feature = "host-pg")]
    sift_inspect_expect: crate::sys::crt::host::sql_misc::sift_inspect_expect,
    #[cfg(feature = "host-pg")]
    sift_check_maintain: crate::sys::crt::host::worker_par::sift_check_maintain,
    #[cfg(feature = "host-pg")]
    sift_par_end: crate::sys::crt::host::worker_par::sift_par_end,
    #[cfg(feature = "host-pg")]
    sift_par_enter: crate::sys::crt::host::worker_par::sift_par_enter,
    #[cfg(feature = "host-pg")]
    sift_par_launch: crate::sys::crt::host::worker_par::sift_par_launch,
    #[cfg(feature = "host-pg")]
    sift_par_setup: crate::sys::crt::host::worker_par::sift_par_setup,
    #[cfg(feature = "host-pg")]
    sift_par_stop: crate::sys::crt::host::worker_par::sift_par_stop,
    #[cfg(feature = "host-pg")]
    sift_par_wait: crate::sys::crt::host::worker_par::sift_par_wait,
    #[cfg(feature = "host-pg")]
    sift_par_worker_end: crate::sys::crt::host::worker_par::sift_par_worker_end,
    #[cfg(feature = "host-pg")]
    sift_worker_ok: crate::sys::crt::host::worker_par::sift_worker_ok,
    #[cfg(feature = "host-pg")]
    sift_mem_budget_bytes: crate::sys::crt::memtrack::sift_mem_budget_bytes,
    #[cfg(feature = "host-pg")]
    sift_mem_init_sub: crate::sys::crt::memtrack::sift_mem_init_sub,
    #[cfg(feature = "host-pg")]
    sift_mem_maint_kb: crate::sys::crt::memtrack::sift_mem_maint_kb,
    #[cfg(feature = "host-pg")]
    sift_mem_par_budget: crate::sys::crt::memtrack::sift_mem_par_budget,
    #[cfg(feature = "host-pg")]
    sift_mem_sort_kb: crate::sys::crt::memtrack::sift_mem_sort_kb,
    #[cfg(feature = "host-pg")]
    sift_mem_trim_if_free: crate::sys::crt::memtrack::sift_mem_trim_if_free,
    #[cfg(feature = "host-pg")]
    sift_log_maint: crate::sys::crt::ops_inspect::sift_log_maint,
    #[cfg(feature = "host-pg")]
    sift_par_divisor: crate::sys::crt::parbuild::sift_par_divisor,
    #[cfg(feature = "host-pg")]
    sift_progress_build: crate::sys::crt::progress_ops::sift_progress_build,
    #[cfg(feature = "host-pg")]
    sift_progress_build_count: crate::sys::crt::progress_ops::sift_progress_build_count,
    #[cfg(feature = "host-pg")]
    sift_progress_build_end: crate::sys::crt::progress_ops::sift_progress_build_end,
    #[cfg(feature = "host-pg")]
    sift_progress_build_mem: crate::sys::crt::progress_ops::sift_progress_build_mem,
    #[cfg(feature = "host-pg")]
    sift_progress_build_phase: crate::sys::crt::progress_ops::sift_progress_build_phase,
    #[cfg(feature = "host-pg")]
    sift_progress_build_rows: crate::sys::crt::progress_ops::sift_progress_build_rows,
    #[cfg(feature = "host-pg")]
    sift_progress_checkpoint: crate::sys::crt::progress_ops::sift_progress_checkpoint,
    #[cfg(feature = "host-pg")]
    sift_sr_release: crate::sys::crt::reader::sift_sr_release,
    #[cfg(feature = "host-pg")]
    sift_sr_unlock: crate::sys::crt::reader::sift_sr_unlock,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_mem_assert_within: crate::sys::crt::test_pg::mem_leak::sift_mem_assert_within,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_memtrack_note: crate::sys::crt::test_pg::mem_leak::sift_memtrack_note,
    #[cfg(feature = "host-pg")]
    sift_job_name: crate::sys::crt::worker::sift_job_name,
    #[cfg(feature = "host-pg")]
    sift_sw_tell: crate::sys::crt::writer::sift_sw_tell,
    #[cfg(feature = "host-pg")]
    sift_store_ops_any: crate::sys::csys::store_ops::sift_store_ops_any,
    #[cfg(feature = "host-pg")]
    sift_vis_end: crate::sys::csys::vis::sift_vis_end,
    #[cfg(feature = "host-pg")]
    sift_vis_begin: crate::sys::csys::vis_entry::sift_vis_begin,
    #[cfg(feature = "host-pg")]
    sift_vis_fetch: crate::sys::csys::vis_entry::sift_vis_fetch,
    #[cfg(feature = "host-pg")]
    sift_vis_filter_page: crate::sys::csys::vis_entry::sift_vis_filter_page,
    #[cfg(feature = "host-pg")]
    sift_vis_sb_mask: crate::sys::csys::vis_entry::sift_vis_sb_mask,
    #[cfg(feature = "host-pg")]
    maint_lock_mode: crate::sys::maint::core_ops::maint_lock_mode,
    #[cfg(feature = "host-pg")]
    maint_unlock_mode: crate::sys::maint::core_ops::maint_unlock_mode,
    #[cfg(feature = "host-pg")]
    sift_maint_register_worker: crate::sys::maint::core_ops_req::sift_maint_register_worker,
    #[cfg(feature = "host-pg")]
    sift_maint_replace: crate::sys::maint::core_ops_req::sift_maint_replace,
    #[cfg(feature = "host-pg")]
    sift_maint_request_worker: crate::sys::maint::core_ops_req::sift_maint_request_worker,
    #[cfg(feature = "host-pg")]
    sift_maint_worker_stay: crate::sys::maint::core_ops_req::sift_maint_worker_stay,
    #[cfg(feature = "host-pg")]
    sift_try_open_index: crate::sys::maint::core_ops_req::sift_try_open_index,
    #[cfg(feature = "host-pg")]
    sift_maint_worker_options: crate::sys::maint::pacer::sift_maint_worker_options,
    #[cfg(feature = "host-pg")]
    sift_pacer_note_foreground: crate::sys::maint::pacer::sift_pacer_note_foreground,
    #[cfg(feature = "host-pg")]
    sift_snap_vis_bytes: crate::sys::root::vis_snapkey::sift_snap_vis_bytes,
    #[cfg(feature = "host-pg")]
    sift_snap_vis_copy: crate::sys::root::vis_snapkey::sift_snap_vis_copy,
    #[cfg(feature = "host-pg")]
    sift_snap_vis_equal: crate::sys::root::vis_snapkey::sift_snap_vis_equal,
    sift_sw_write_spool: crate::sys::runtime::stream::sift_sw_write_spool,
    sift_wt_write_seghdr: crate::sys::runtime::stream::sift_wt_write_seghdr,
    #[cfg(feature = "host-pg")]
    sift_agg_join_paths: crate::sys::shm::agg_join::exports::sift_agg_join_paths,
    #[cfg(feature = "host-pg")]
    sift_agg_materialize_inner: crate::sys::shm::agg_join::exports::sift_agg_materialize_inner,
    #[cfg(feature = "host-pg")]
    sift_agg_rels_have_index: crate::sys::shm::agg_join::exports::sift_agg_rels_have_index,
    #[cfg(feature = "host-pg")]
    sift_query_touches_sift: crate::sys::shm::agg_join::exports::sift_query_touches_sift,
    #[cfg(feature = "host-pg")]
    sift_agg_unnest_apply_rel: crate::unnest_pg::plan_cost::sift_agg_unnest_apply_rel,
};

/// The host's half of the contract: binds the table before any BM25 entry point runs.
pub(super) fn register() {
    register_host(&TABLE);
}
