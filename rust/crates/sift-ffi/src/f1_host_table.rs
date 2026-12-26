//! The engine services `sift-pg-f1` calls, bound to their implementations in this crate.

use sift_pg_f1::host::{F1Host, register_host};

static TABLE: F1Host = F1Host {
    sift_agg_refusal_row: crate::agg::plan::ir::shape_refuse::sift_agg_refusal_row,
    #[cfg(feature = "host-pg")]
    sift_rs_col_is_scope_journal: crate::agg::plan::maint::col_am::sift_rs_col_is_scope_journal,
    #[cfg(feature = "host-pg")]
    promote_locked: crate::agg::plan::maint::entry::promote_locked,
    #[cfg(feature = "host-pg")]
    sift_index_quarantined: crate::agg::plan::maint::entry::sift_index_quarantined,
    #[cfg(feature = "host-pg")]
    sift_maint_inputs: crate::agg::plan::maint::entry::sift_maint_inputs,
    #[cfg(feature = "host-pg")]
    sift_mops_of: crate::agg::plan::maint::entry::sift_mops_of,
    #[cfg(feature = "host-pg")]
    sift_mops_rewrite_ex: crate::agg::plan::maint::entry::sift_mops_rewrite_ex,
    #[cfg(feature = "host-pg")]
    sift_agg_json_float_int: crate::agg::plan::pb::exports::part3::sift_agg_json_float_int,
    #[cfg(feature = "host-pg")]
    sift_index_known_out: crate::agg::plan::quarantine::orch::sift_index_known_out,
    #[cfg(feature = "host-pg")]
    sift_keymap_type: crate::agg::plan::scope::col_keys::sift_keymap_type,
    #[cfg(feature = "host-pg")]
    sift_member_hash_bytes: crate::agg::plan::scope::col_keys::sift_member_hash_bytes,
    #[cfg(feature = "host-pg")]
    sift_keymap_column_refusal: crate::agg::plan::scope::keymap::sift_keymap_column_refusal,
    #[cfg(feature = "host-pg")]
    sift_keymap_hold: crate::agg::plan::scope::keymap::sift_keymap_hold,
    #[cfg(feature = "host-pg")]
    sift_keymap_member_hash: crate::agg::plan::scope::keymap::sift_keymap_member_hash,
    #[cfg(feature = "host-pg")]
    sift_keymap_release: crate::agg::plan::scope::keymap::sift_keymap_release,
    #[cfg(feature = "host-pg")]
    sift_member_hash: crate::agg::plan::scope::keymap::sift_member_hash,
    #[cfg(feature = "host-pg")]
    sift_unnest_float_int: crate::agg::plan::unnest::cursor::sift_unnest_float_int,
    #[cfg(feature = "host-pg")]
    sift_rs_f1_src_bridge_narrow: crate::f1::engine::misc_driver::sift_rs_f1_src_bridge_narrow,
    #[cfg(feature = "host-pg")]
    sift_rs_f1_src_fill_heap: crate::f1::engine::misc_driver::sift_rs_f1_src_fill_heap,
    #[cfg(feature = "host-pg")]
    sift_rs_f1_src_vet: crate::f1::engine::misc_driver::sift_rs_f1_src_vet,
    #[cfg(feature = "host-pg")]
    sift_r3_cache_delete_context: crate::f2::manifest::fm_leaf::sift_r3_cache_delete_context,
    sift_rs_cc_drop: crate::f2::storage::codec::core::sift_rs_cc_drop,
    sift_rs_cc_get: crate::f2::storage::codec::core::sift_rs_cc_get,
    sift_rs_cc_open: crate::f2::storage::codec::core::sift_rs_cc_open,
    #[cfg(feature = "host-pg")]
    sift_cache_limit_bytes: sift_pg_runtime::crt::cachebudget_evict::sift_cache_limit_bytes,
    #[cfg(feature = "host-pg")]
    sift_cache_register: sift_pg_runtime::crt::cachebudget_evict::sift_cache_register,
    #[cfg(feature = "host-pg")]
    sift_cache_scan_bytes: sift_pg_runtime::crt::cachebudget_evict::sift_cache_scan_bytes,
    #[cfg(feature = "host-pg")]
    sift_cache_tick: sift_pg_runtime::crt::cachebudget_evict::sift_cache_tick,
    #[cfg(feature = "host-pg")]
    sift_cache_used_in_xact: sift_pg_runtime::crt::cachebudget_evict::sift_cache_used_in_xact,
    #[cfg(feature = "host-pg")]
    sift_rs_r3_cache_commit: sift_pg_runtime::crt::cachebudget_evict::sift_rs_r3_cache_commit,
    #[cfg(feature = "host-pg")]
    sift_rs_r3_cache_room: sift_pg_runtime::crt::cachebudget_evict::sift_rs_r3_cache_room,
    #[cfg(feature = "host-pg")]
    sift_cache_delete_context: sift_pg_runtime::crt::cachebudget_ops::sift_cache_delete_context,
    #[cfg(feature = "host-pg")]
    sift_rs_r3_cache_adopt_in: sift_pg_runtime::crt::cachebudget_ops::sift_rs_r3_cache_adopt_in,
    #[cfg(feature = "host-pg")]
    sift_subxact_callback: sift_pg_runtime::crt::dispatch::sift_subxact_callback,
    #[cfg(feature = "host-pg")]
    sift_xact_callback: sift_pg_runtime::crt::dispatch::sift_xact_callback,
    #[cfg(feature = "host-pg")]
    sift_xact_touch: sift_pg_runtime::crt::dispatch::sift_xact_touch,
    #[cfg(feature = "host-pg")]
    sift_catalog: sift_pg_runtime::crt::catalog_callbacks::sift_catalog,
    #[cfg(feature = "host-pg")]
    sift_errctx_pop: sift_pg_runtime::crt::errctx_extlock::sift_errctx_pop,
    #[cfg(feature = "host-pg")]
    sift_errctx_push: sift_pg_runtime::crt::errctx_extlock::sift_errctx_push,
    #[cfg(feature = "host-pg")]
    sift_errctx_push_diagnostic: sift_pg_runtime::crt::errctx_extlock::sift_errctx_push_diagnostic,
    #[cfg(feature = "host-pg")]
    sift_extension_any_held: sift_pg_runtime::crt::errctx_extlock::sift_extension_any_held,
    #[cfg(feature = "host-pg")]
    sift_extension_unlock: sift_pg_runtime::crt::errctx_extlock::sift_extension_unlock,
    #[cfg(feature = "host-pg")]
    sift_rs_r3_check_step: sift_pg_runtime::crt::errctx_extlock::sift_rs_r3_check_step,
    #[cfg(feature = "host-pg")]
    sift_rs_r3_extension_lock: sift_pg_runtime::crt::errctx_extlock::sift_rs_r3_extension_lock,
    #[cfg(feature = "host-pg")]
    sift_cache_adopt: sift_pg_runtime::crt::host::cache_prog::sift_cache_adopt,
    #[cfg(feature = "host-pg")]
    sift_cache_adopt_in: sift_pg_runtime::crt::host::cache_prog::sift_cache_adopt_in,
    #[cfg(feature = "host-pg")]
    sift_cache_free: sift_pg_runtime::crt::host::cache_prog::sift_cache_free,
    #[cfg(feature = "host-pg")]
    sift_cache_room: sift_pg_runtime::crt::host::cache_prog::sift_cache_room,
    #[cfg(feature = "host-pg")]
    sift_wt_abort: sift_pg_runtime::crt::host::io_stream::sift_wt_abort,
    #[cfg(feature = "host-pg")]
    sift_horizon_removable: sift_pg_runtime::crt::host::runtime::sift_horizon_removable,
    #[cfg(feature = "host-pg")]
    sift_shm_register_before_exit:
        sift_pg_runtime::crt::host::shm_budget_host::sift_shm_register_before_exit,
    #[cfg(feature = "host-pg")]
    sift_mem_budget_bytes: sift_pg_runtime::crt::memtrack::sift_mem_budget_bytes,
    #[cfg(feature = "host-pg")]
    sift_mem_init_sub: sift_pg_runtime::crt::memtrack::sift_mem_init_sub,
    #[cfg(feature = "host-pg")]
    sift_mem_maint_kb: sift_pg_runtime::crt::memtrack::sift_mem_maint_kb,
    #[cfg(feature = "host-pg")]
    sift_mem_pressure: sift_pg_runtime::crt::memtrack::sift_mem_pressure,
    #[cfg(feature = "host-pg")]
    sift_mem_trim_os: sift_pg_runtime::crt::memtrack::sift_mem_trim_os,
    #[cfg(feature = "host-pg")]
    sift_mem_used: sift_pg_runtime::crt::memtrack::sift_mem_used,
    #[cfg(feature = "host-pg")]
    sift_rs_r3_meta_resolve_major: sift_pg_runtime::crt::meta_peek::sift_rs_r3_meta_resolve_major,
    #[cfg(feature = "host-pg")]
    sift_log_maint: sift_pg_runtime::crt::ops_inspect::sift_log_maint,
    #[cfg(feature = "host-pg")]
    sift_warn_due: sift_pg_runtime::crt::ops_inspect::sift_warn_due,
    #[cfg(feature = "host-pg")]
    sift_rs_r3_sr_get: sift_pg_runtime::crt::reader::sift_rs_r3_sr_get,
    #[cfg(feature = "host-pg")]
    sift_rs_r3_sr_init: sift_pg_runtime::crt::reader::sift_rs_r3_sr_init,
    #[cfg(feature = "host-pg")]
    sift_rs_r3_sr_read_ranges: sift_pg_runtime::crt::reader::sift_rs_r3_sr_read_ranges,
    #[cfg(feature = "host-pg")]
    sift_sr_point: sift_pg_runtime::crt::reader::sift_sr_point,
    #[cfg(feature = "host-pg")]
    sift_sr_release: sift_pg_runtime::crt::reader::sift_sr_release,
    #[cfg(feature = "host-pg")]
    sift_sr_unlock: sift_pg_runtime::crt::reader::sift_sr_unlock,
    #[cfg(feature = "host-pg")]
    sift_col_marks_note: sift_pg_runtime::crt::reads::sift_col_marks_note,
    #[cfg(feature = "host-pg")]
    sift_col_marks_take: sift_pg_runtime::crt::reads::sift_col_marks_take,
    #[cfg(feature = "host-pg")]
    sift_cwbuf_decoded_note: sift_pg_runtime::crt::reads::sift_cwbuf_decoded_note,
    #[cfg(feature = "host-pg")]
    sift_reads_pending: sift_pg_runtime::crt::reads::sift_reads_pending,
    #[cfg(feature = "host-pg")]
    sift_scans_paid: sift_pg_runtime::crt::reads::sift_scans_paid,
    #[cfg(feature = "host-pg")]
    sift_wait_event: sift_pg_runtime::crt::small_pg::sift_wait_event,
    #[cfg(feature = "host-pg")]
    sift_rs_r3_srun_add: sift_pg_runtime::crt::sortruns::sift_rs_r3_srun_add,
    #[cfg(feature = "host-pg")]
    sift_rs_r3_srun_cur_chunk: sift_pg_runtime::crt::sortruns::sift_rs_r3_srun_cur_chunk,
    #[cfg(feature = "host-pg")]
    sift_rs_r3_srun_cur_init: sift_pg_runtime::crt::sortruns::sift_rs_r3_srun_cur_init,
    #[cfg(feature = "host-pg")]
    sift_rs_r3_srun_cur_peek: sift_pg_runtime::crt::sortruns::sift_rs_r3_srun_cur_peek,
    #[cfg(feature = "host-pg")]
    sift_rs_r3_srun_range: sift_pg_runtime::crt::sortruns::sift_rs_r3_srun_range,
    #[cfg(feature = "host-pg")]
    sift_srun_cur_seek: sift_pg_runtime::crt::sortruns::sift_srun_cur_seek,
    #[cfg(feature = "host-pg")]
    sift_srun_init: sift_pg_runtime::crt::sortruns::sift_srun_init,
    #[cfg(feature = "host-pg")]
    sift_srun_reset: sift_pg_runtime::crt::sortruns::sift_srun_reset,
    #[cfg(feature = "host-pg")]
    sift_rs_r3_store_block_extents: sift_pg_runtime::crt::verify::sift_rs_r3_store_block_extents,
    #[cfg(feature = "host-pg")]
    sift_rs_r3_store_immutable_extents:
        sift_pg_runtime::crt::verify::sift_rs_r3_store_immutable_extents,
    #[cfg(feature = "host-pg")]
    sift_rs_r3_store_orphans: sift_pg_runtime::crt::verify::sift_rs_r3_store_orphans,
    #[cfg(feature = "host-pg")]
    sift_rs_r3_store_segment_blocks_since:
        sift_pg_runtime::crt::verify::sift_rs_r3_store_segment_blocks_since,
    #[cfg(feature = "host-pg")]
    sift_rs_r3_sw_finish: sift_pg_runtime::crt::writer::sift_rs_r3_sw_finish,
    #[cfg(feature = "host-pg")]
    sift_rs_r3_sw_write: sift_pg_runtime::crt::writer::sift_rs_r3_sw_write,
    #[cfg(feature = "host-pg")]
    sift_dsm_unmap: sift_pg_runtime::csys::dsmreg_entry::sift_dsm_unmap,
    #[cfg(feature = "host-pg")]
    sift_dsm_why: sift_pg_runtime::csys::shm_dsmreg::sift_dsm_why,
    #[cfg(feature = "host-pg")]
    sift_api_shrink_blocked_by: sift_pg_runtime::csys::sql_api::sift_api_shrink_blocked_by,
    #[cfg(feature = "host-pg")]
    sift_inspect_set_busy: sift_pg_runtime::csys::sql_api::sift_inspect_set_busy,
    #[cfg(feature = "host-pg")]
    sift_rs_vis_begin: sift_pg_runtime::csys::vis::sift_rs_vis_begin,
    #[cfg(feature = "host-pg")]
    sift_rs_vis_blocks_allvisible: sift_pg_runtime::csys::vis::sift_rs_vis_blocks_allvisible,
    #[cfg(feature = "host-pg")]
    sift_rs_vis_range_allvisible: sift_pg_runtime::csys::vis::sift_rs_vis_range_allvisible,
    #[cfg(feature = "host-pg")]
    sift_maint_unlock: sift_pg_runtime::maint::core_ops::sift_maint_unlock,
    #[cfg(feature = "host-pg")]
    sift_maint_standby_info: sift_pg_runtime::maint::pace_crash::sift_maint_standby_info,
    #[cfg(feature = "host-pg")]
    sift_pacer_note_lock_yield: sift_pg_runtime::maint::pacer::sift_pacer_note_lock_yield,
    #[cfg(feature = "host-pg")]
    sift_vacuum_rewrite_cap: sift_pg_runtime::maint::vacuum::sift_vacuum_rewrite_cap,
    #[cfg(feature = "host-pg")]
    sift_col_leaf_clustering: sift_pg_runtime::root::col::cluster::sift_col_leaf_clustering,
    #[cfg(feature = "host-pg")]
    sift_cdict_cache_budget: sift_pg_runtime::root::col::dictcache_api::sift_cdict_cache_budget,
    #[cfg(feature = "host-pg")]
    sift_cdict_parsed_bytes: sift_pg_runtime::root::col::dictcache_api::sift_cdict_parsed_bytes,
    #[cfg(feature = "host-pg")]
    sift_cdict_retire: sift_pg_runtime::root::col::dictcache_api::sift_cdict_retire,
    #[cfg(feature = "host-pg")]
    sift_cseg_bisect: sift_pg_runtime::root::col::dictcache_api::sift_cseg_bisect,
    #[cfg(feature = "host-pg")]
    sift_cseg_bisect_find: sift_pg_runtime::root::col::dictcache_api::sift_cseg_bisect_find,
    #[cfg(feature = "host-pg")]
    sift_cseg_bisect_slots: sift_pg_runtime::root::col::dictcache_api::sift_cseg_bisect_slots,
    #[cfg(feature = "host-pg")]
    sift_cseg_dict_asked: sift_pg_runtime::root::col::dictcache_api::sift_cseg_dict_asked,
    #[cfg(feature = "host-pg")]
    sift_cseg_dict_heavy: sift_pg_runtime::root::col::dictcache_api::sift_cseg_dict_heavy,
    #[cfg(feature = "host-pg")]
    sift_cseg_dict_nokeep: sift_pg_runtime::root::col::dictcache_api::sift_cseg_dict_nokeep,
    #[cfg(feature = "host-pg")]
    sift_cseg_dict_peek: sift_pg_runtime::root::col::dictcache_api::sift_cseg_dict_peek,
    #[cfg(feature = "host-pg")]
    sift_cseg_dict_spent: sift_pg_runtime::root::col::dictcache_api::sift_cseg_dict_spent,
    #[cfg(feature = "host-pg")]
    sift_cseg_gordh_find: sift_pg_runtime::root::col::dictcache_api::sift_cseg_gordh_find,
    #[cfg(feature = "host-pg")]
    sift_cseg_gordh_grew: sift_pg_runtime::root::col::dictcache_api::sift_cseg_gordh_grew,
    #[cfg(feature = "host-pg")]
    sift_cseg_gordh_keep: sift_pg_runtime::root::col::dictcache_api::sift_cseg_gordh_keep,
    #[cfg(feature = "host-pg")]
    sift_cseg_head_find: sift_pg_runtime::root::col::dictcache_api::sift_cseg_head_find,
    #[cfg(feature = "host-pg")]
    sift_cseg_head_keep: sift_pg_runtime::root::col::dictcache_api::sift_cseg_head_keep,
    #[cfg(feature = "host-pg")]
    sift_cseg_lens_find: sift_pg_runtime::root::col::dictcache_api::sift_cseg_lens_find,
    #[cfg(feature = "host-pg")]
    sift_cseg_lens_keep: sift_pg_runtime::root::col::dictcache_api::sift_cseg_lens_keep,
    #[cfg(feature = "host-pg")]
    sift_cseg_pts_find: sift_pg_runtime::root::col::dictcache_api::sift_cseg_pts_find,
    #[cfg(feature = "host-pg")]
    sift_cseg_pts_keep: sift_pg_runtime::root::col::dictcache_api::sift_cseg_pts_keep,
    #[cfg(feature = "host-pg")]
    sift_cseg_sets_find: sift_pg_runtime::root::col::dictcache_api::sift_cseg_sets_find,
    #[cfg(feature = "host-pg")]
    sift_cseg_sets_keep: sift_pg_runtime::root::col::dictcache_api::sift_cseg_sets_keep,
    #[cfg(feature = "host-pg")]
    sift_cseg_zones_find: sift_pg_runtime::root::col::dictcache_api::sift_cseg_zones_find,
    #[cfg(feature = "host-pg")]
    sift_cseg_zones_keep: sift_pg_runtime::root::col::dictcache_api::sift_cseg_zones_keep,
    #[cfg(feature = "host-pg")]
    #[cfg(feature = "testing")]
    sift_stream_dict_count: sift_pg_runtime::root::col::dictcache_api::sift_stream_dict_count,
    #[cfg(feature = "host-pg")]
    sift_col_shred_leaf: sift_pg_runtime::root::col::jsonb::sift_col_shred_leaf,
    #[cfg(feature = "host-pg")]
    sift_col_def_typid: sift_pg_runtime::root::col::types::sift_col_def_typid,
    #[cfg(feature = "host-pg")]
    sift_col_int_datum: sift_pg_runtime::root::col::types::sift_col_int_datum,
    #[cfg(feature = "host-pg")]
    sift_col_leaf_store: sift_pg_runtime::root::col::types::sift_col_leaf_store,
    #[cfg(feature = "host-pg")]
    sift_col_numeric_scale: sift_pg_runtime::root::col::types::sift_col_numeric_scale,
    #[cfg(feature = "host-pg")]
    sift_col_type_of_oid: sift_pg_runtime::root::col::types::sift_col_type_of_oid,
};

pub fn register() {
    register_host(&TABLE);
}
