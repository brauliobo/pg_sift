use crate::shared::*;
use core::ffi::{c_char, c_int, c_void};
pub use sift_abi::bytes::read_u16_le;
use sift_abi::handles::AggVisMap;
pub use sift_abi::hash::fmix64;
use sift_abi::{HostMemCtx, HostParallelLeader, HostRel, HostSnap, PgList, SiftErrBuf, SiftStatus};
pub use sift_pg_f2_storage::manifest::col_delta::cd_att_bit;
pub use sift_pg_f2_storage::manifest::col_delta::chain::sift_col_delta_chain_free;
pub use sift_pg_f2_storage::manifest::col_delta_idx::patch_next;
pub use sift_pg_f2_storage::manifest::col_delta_overlay::iter::{
    sift_col_delta_find_row, sift_col_delta_gran_map, sift_col_delta_patches_all, sift_col_delta_patches_of,
    sift_rs_col_delta_part_map_free,
};
pub use sift_pg_f2_storage::manifest::col_delta_types::col_kind;
pub use sift_pg_f2_storage::manifest::core_f2::sift_manifest_publish_unlock;
pub use sift_pg_f2_storage::manifest::fm_entry::{
    sift_cdi_patch_granule, sift_cdi_resize_elem_arr, sift_cdi_schema_parent, sift_cdi_walk_group,
};
pub use sift_pg_f2_storage::manifest::fsm::entry::{
    sift_fsm_effective_high_water, sift_fsm_is_meta_block, sift_fsm_meta_short_below, sift_fsm_meta_used_from,
    sift_fsm_move_meta_below, sift_fsm_rehome_lists, sift_fsm_reusable_blocks, sift_fsm_shrink_block,
    sift_fsm_slab_rehome_start, sift_fsm_slab_room_below, sift_fsm_tail_coarse, sift_fsm_tail_shrink,
};
pub use sift_pg_f2_storage::manifest::fsm::rehome_coalesce::sift_fsm_meta_move_set;
pub use sift_pg_f2_storage::manifest::fsm::release_guard::{UncommittedGuard, sift_fsm_release_part_quiet};
pub use sift_pg_f2_storage::manifest::fsm::rt::sift_fsm_alloc_below;
pub use sift_pg_f2_storage::manifest::fsm::rt_reclaim::sift_fsm_reclaim_maintenance;
pub use sift_pg_f2_storage::manifest::fsm::rt_release::{
    sift_fsm_meta_pool_drain, sift_fsm_quarantine_backpressure_min, sift_fsm_reclaim, sift_fsm_reclaim_exclusive,
    sift_fsm_rehome_cut, sift_fsm_release,
};
pub use sift_pg_f2_storage::manifest::fsm::rt_sweep::{sift_fsm_mark_clean_init, sift_fsm_note_orphans};
pub use sift_pg_f2_storage::manifest::mf::rt_parts::{
    sift_manifest_read_scopes, sift_source_begin, sift_source_close, sift_source_next,
};
pub use sift_pg_f2_storage::manifest::mf::rt_read::{sift_manifest_any_partition, sift_manifest_walk_partitions};
pub use sift_pg_f2_storage::manifest::mf::rt_tail::{
    sift_part_tail_read, sift_plan_ensure_hydrated, sift_plan_ensure_inputs, sift_plan_has_l0, sift_plan_hydrated_get,
};
pub use sift_pg_f2_storage::manifest::mf::rt_write::sift_manifest_commit_directory;
pub use sift_pg_f2_storage::manifest::prog_vm_rt::{
    sift_f2_progress_part_done, sift_f2_progress_parts, sift_f2_progress_phase,
};
pub use sift_pg_f2_storage::manifest::rt::bulk::{sift_f2_chain_read, sift_f2_chain_write};
pub use sift_pg_f2_storage::manifest::rt::inspect::sift_f2_inspect_free;
pub use sift_pg_f2_storage::manifest::rt::io_meta::{sift_f2_track_metadata, sift_xlog_done};
pub use sift_pg_f2_storage::storage::abi::granule::maxalign64;
pub use sift_pg_f2_storage::storage::build::delta_hooks::sift_f2d_f24_ext_write_allowed;
pub use sift_pg_f2_storage::storage::build::metadata_hooks::sift_f2d_col_def_is_wide;
pub use sift_pg_f2_storage::storage::codec::blob::pad8;
pub use sift_pg_f2_storage::storage::col_delta::srv_scan::sift_cdi_read_tids;
pub use sift_pg_f2_storage::storage::common::{
    host_free_ptr, part_buf_append, part_buf_free, part_buf_reserve, read_u64_le,
};
pub use sift_pg_f2_storage::storage::compact::corr_row::{
    sift_corr_row_diff_after_fold, sift_corr_row_snapshot_before_fold,
};
pub use sift_pg_f2_storage::storage::compact::hybrid::exec::sift_dicts_section;
pub use sift_pg_f2_storage::storage::compact::hybrid::splice::sift_derived_list_assemble;
pub use sift_pg_f2_storage::storage::compact::runner::hybrid::dict_api::sift_hybrid_encode_col_dcodes;
pub use sift_pg_f2_storage::storage::compact::runner::par_api::maxalign;
pub use sift_pg_f2_storage::storage::compact::runner::vac::req_plan_api::{
    sift_f2_maint_request, sift_f2_maint_request_tier,
};
pub use sift_pg_f2_storage::storage::compact::runner::xform_lineage_api::{
    SiftTransformDraftCaptureGenericArgs, sift_compact_lineage_dict_map, sift_compact_lineage_read_desc,
    sift_compact_lineage_source_gens, sift_transform_collect_inline_inputs, sift_transform_draft_add_folds,
    sift_transform_draft_capture_generic,
};
pub use sift_pg_f2_storage::storage::compact::runner::xform_log_api::{
    sift_transform_abort, sift_transform_max_seq_at_version, sift_transform_part_blocks, sift_transform_prepare_batch,
    sift_transform_prune, transform_sources,
};
pub use sift_pg_f2_storage::storage::compact::runner::xform_rcache_api::{
    sift_transform_read_root, sift_transform_root_cache_repoint, sift_transform_root_free,
};
pub use sift_pg_f2_storage::storage::compact::xform::batch::sift_transform_draft_free;
pub use sift_pg_f2_storage::storage::compact::xform::ops::sift_transform_read_preagg_corrs;
pub use sift_pg_f2_storage::storage::compact::xform::resolve::{
    sift_transform_has_folded, sift_transform_to_scope_log,
};
pub use sift_pg_f2_storage::storage::cube::core::{
    sift_dset_filter_cube_row, sift_dset_filter_pick, sift_sday_null_leaves,
};
pub use sift_pg_f2_storage::storage::cube::fit::sift_tstride_build;
pub use sift_pg_f2_storage::storage::cube::meas::sift_scope_base_bins_of;
pub use sift_pg_f2_storage::storage::cube::scope::sift_scope_router_wants_part;
pub use sift_pg_f2_storage::storage::granule::codes::sift_granule_part_dict;
pub use sift_pg_f2_storage::storage::granule::part::read::{granule_head_ok, granule_section};
pub use sift_pg_f2_storage::storage::granule::vec::layout::{dict_views, sift_granule_dict_materialize_range};
pub use sift_pg_f2_storage::storage::l0::del::pend::stamp::{sift_pdel_idx_build, sift_pdel_idx_chain};
pub use sift_pg_f2_storage::storage::l0::del::sift_pend_del_stamp;
pub use sift_pg_f2_storage::storage::l0::delvec::api::{
    sift_dv_dirty_granules, sift_dv_mask64, sift_dv_read, sift_dv_read_stream, sift_dv_refresh_desc, sift_dv_stamp,
    sift_dv_stream_len, sift_dv_visible_rows,
};
pub use sift_pg_f2_storage::storage::l0::delvec::dv_exports::sift_dv_granule;
pub use sift_pg_f2_storage::storage::l0::delvec::fxid_precedes;
pub use sift_pg_f2_storage::storage::l0::ops::slab::{show_heap_rows, show_slab, sift_l0_slab_stamp};
pub use sift_pg_f2_storage::storage::l0::ops::stage_exports::sift_stage_has_pending;
pub use sift_pg_f2_storage::storage::l0::rdep::{
    sift_rdep_add_i64, sift_rdep_builder_finish, sift_rdep_builder_free, sift_rdep_builder_init,
};
pub use sift_pg_f2_storage::storage::l0::rowbuf::api::{sift_rowbuf_add_granule_cols, sift_rowbuf_new};
pub use sift_pg_f2_storage::storage::l0::rowbuf::buf_granule::{sift_rowbuf_free, sift_rowbuf_rows};
pub use sift_pg_f2_storage::storage::l0::rowbuf::sift_r3_rb_granule_rows;
pub use sift_pg_f2_storage::storage::l0::zone_verdict::sift_f2_zone_verdict;
pub use sift_pg_f2_storage::storage::leaf::{
    pg_list_len, pg_list_len as sift_r3_pg_list_len, pg_list_nth, pg_list_nth as sift_r3_pg_list_nth, pg_list_nth_int,
    pg_mcxt_alloc, pg_mcxt_current, pg_mcxt_parent, pg_mcxt_switch, pg_pfree, pg_slot_getattr,
};
pub use sift_pg_f2_storage::storage::lookup::build_read::finish::{
    sift_derived_list_abort, sift_derived_list_add, sift_derived_list_finish, sift_derived_list_set_deps_out,
};
pub use sift_pg_f2_storage::storage::lookup::build_read::{
    sift_derived_list_begin_on_view, sift_derived_list_build_granule_current, sift_derived_list_copy_granule_remap,
    sift_derived_list_remap_granule, sift_derived_list_skip_granule, sift_derived_list_used,
};
pub use sift_pg_f2_storage::storage::lookup::codecs::{decode_raw_cube, sift_lookup_raw_open};
pub use sift_pg_f2_storage::storage::lookup::decl_cache::{
    LookupCacheHost, LookupDeclErr, is_bypass_suffix, lookup_decl, lookup_stage_name, parse_lookup_decl,
    sift_rs_deps_base_zones_pruned, sift_rs_dirty_view_insert, sift_rs_dirty_view_probe, sift_rs_entity_cache_erase,
    sift_rs_entity_cache_find, sift_rs_entity_cache_put, sift_rs_entity_filter_missing_fks, sift_rs_lookup_lru_evict,
    sift_rs_lookup_lru_find, sift_rs_lookup_lru_insert, sift_rs_lookup_lru_stats, sift_rs_lookup_match_leaf,
    sift_rs_str_pool_find, sift_rs_str_pool_insert,
};
pub use sift_pg_f2_storage::storage::lookup::deps_writer::{
    SiftDepsWriterCopySlotArgs, sift_deps_writer_begin, sift_deps_writer_close, sift_deps_writer_copy_slot,
    sift_deps_writer_finish, sift_deps_writer_has_rdep,
};
pub use sift_pg_f2_storage::storage::lookup::dict::{
    SiftRsLookupCollectPrefetchFksArgs, sift_rs_lookup_btree_last_key, sift_rs_lookup_collect_prefetch_fks,
    sift_rs_lookup_hdr_attrs_mask,
};
pub use sift_pg_f2_storage::storage::lookup::impact::{
    SiftLookupPlanCtxInitArgs, SiftLookupPlanPartArgs, sift_lookup_plan_ctx_init, sift_lookup_plan_part,
};
pub use sift_pg_f2_storage::storage::lookup::raw_map::{sift_derived_list_matches_plan, validate_list_header};
pub use sift_pg_f2_storage::storage::lookup::route::lookup_route_finish;
pub use sift_pg_f2_storage::storage::meta::plan::{
    sift_col_meta_read_tail, sift_col_meta_tail_apply, sift_col_meta_tail_check_hdr,
};
pub use sift_pg_f2_storage::storage::part::base::api::sift_part_section;
pub use sift_pg_f2_storage::storage::part::base::api::{
    sift_part_blocks, sift_part_in_memory, sift_part_move_tail, sift_part_move_tail_guarded, sift_part_open_desc,
    sift_part_read_section, sift_part_read_section_bytes, sift_part_read_section_prefix, sift_part_section_length,
    sift_part_view_section, sift_part_write,
};
pub use sift_pg_f2_storage::storage::part::base::format_exports::{sift_part_write_cost, sift_r3_part_write};
pub use sift_pg_f2_storage::storage::part::base::sift_part_open;
pub use sift_pg_f2_storage::storage::part::granule_state::cd_att_bit as granule_cd_att_bit;
pub use sift_pg_f2_storage::storage::part::granule_state::sift_granule_state_digest_col_patch;
pub use sift_pg_f2_storage::storage::part::marks::sift_f2_key_plan;
pub use sift_pg_f2_storage::storage::part::prune::{
    sift_f2_entry_overlaps, sift_f2_granule_spans, sift_f2_key_set, sift_f2_part_meets_time, sift_f2_part_overlaps,
};
pub use sift_pg_f2_storage::storage::part::vis::{
    sift_vis_granule_inserts_settled, sift_vis_inserted_cached, sift_vis_part_inserts_settled, sift_vis_snap_xmin,
};
pub use sift_pg_f2_storage::storage::preagg::rollup::{
    SiftPreaggRollupElideArgs, SiftPreaggSecGranCellsArgs, sift_preagg_rollup_elidable, sift_preagg_rollup_elide,
    sift_preagg_sec_gran_cells,
};
pub use sift_pg_f2_storage::storage::preagg::types::read_spec_to_rust;
pub use sift_pg_f2_storage::storage::preagg::v2_add::{
    SiftRsPreaggV2AddSelectedArgs, sift_rs_preagg_v2_add_selected, sift_rs_preagg_v2_grow,
    sift_rs_preagg_v2_remap_images, sift_rs_preagg_v2_skip_granule,
};
pub use sift_pg_f2_storage::storage::preagg::v2_join::{sift_preagg_v2_copy_granule, sift_rs_preagg_v2_join};

pub use sift_pg_f2_storage::storage::preagg::v2_stage::{
    build_cube_bytes, sift_preagg_build_fits, sift_preagg_v2_stage_granules, sift_rs_preagg_v2_finish_ng,
};
pub use sift_pg_f2_storage::storage::preagg::v2_wire::{open_embedded, wire_layout_buf};
pub use sift_pg_f2_storage::storage::root::cache::views::{
    SiftPlanScopeMapPutArgs, sift_plan_scope_map_get, sift_plan_scope_map_put,
};
pub use sift_pg_f2_storage::storage::root::cache::{sift_plan_cache_get, sift_plan_cache_get_plan};
pub use sift_pg_f2_storage::storage::root::check::sift_f2_check_part;
pub use sift_pg_f2_storage::storage::root::dml::write::{sift_f2_settled_manifest, sift_f2_try_settled_manifest};
pub use sift_pg_f2_storage::storage::root::entry::{sift_f2_pending_dead_head, sift_f2_staged_index};
pub use sift_pg_f2_storage::storage::root::journal::ops::sift_f2_journal_flush;
pub use sift_pg_f2_storage::storage::root::rel::meta::sift_col_meta_upgrade_minor;
pub use sift_pg_f2_storage::storage::root::rel::meta_ops::{sift_col_meta_note_ok, sift_col_meta_read};
pub use sift_pg_f2_storage::storage::root::rel::rel::{sift_f2_def_map_key, sift_f2_def_top_key};
pub use sift_pg_f2_storage::storage::root::stor::{sift_derived_proj_spec, sift_proj_host_fill_col};
pub use sift_pg_f2_storage::storage::root::tail::rehome::sift_f2_reclaimable_blocks;
pub use sift_pg_f2_storage::storage::root::tail::sift_tail_write_below_cut;
pub use sift_pg_f2_storage::storage::root::trampolines::{
    sift_part_decoded_size, sift_skip_open, sift_skip_probe, sift_skip_query, sift_tid_hash_find,
};
pub use sift_pg_f2_storage::storage::root::view::{decode_column, sift_f2_decode_keyp, sift_f2_rowbuf_view};
pub use sift_pg_f2_storage::storage::store::jsonb::sift_f2_path_granule_exact;
pub use sift_pg_f2_storage::storage::store::sift_f2_store_open;
#[cfg(feature = "testing")]
pub use sift_pg_f2_storage_maint::storage::test_sql::{
    common_capi::f2t_dir_rows,
    stats::{
        sift_f2_build_add_derived_temp, sift_f2_build_set_derived_parts, sift_f2_build_set_derived_workers,
        sift_f2_build_stats_reset,
    },
};
use std::sync::OnceLock;
static HOST: OnceLock<&'static F2ScopeHost> = OnceLock::new();
pub fn register_host(table: &'static F2ScopeHost) {
    HOST.get_or_init(|| table);
}
#[inline]
fn host() -> &'static F2ScopeHost {
    match HOST.get() {
        Some(table) => table,
        None => sift_pg_base::host_unregistered("F2ScopeHost"),
    }
}
pub use sift_pg_agg_exec::abi::handles::sift_agg_gsink_emit;
pub use sift_pg_agg_exec::abi::spec::agg_col_same;
pub use sift_pg_agg_exec::common::agg_class_of_oid;
pub use sift_pg_agg_exec::filter::eval::{sift_clause_eval, sift_clause_reads, sift_in_set_build};
pub use sift_pg_agg_exec::generic::exports::sift_agg_vec_of_gen;
pub use sift_pg_agg_exec::group::cells::sift_agg_group_takes_cells;
pub use sift_pg_agg_exec::group::summary::sift_agg_group_exec_budget;
pub use sift_pg_agg_exec::par::group_key::sift_par_group_spec_holds;
pub use sift_pg_agg_exec::par::group_p2::sift_par_group_create;
pub use sift_pg_agg_exec::par::pin::sift_par_unnest_batch;
pub use sift_pg_agg_exec::par::pin_run::sift_agg_pin_fold_words;
pub use sift_pg_agg_exec::par::pin_workers::sift_par_unnest_shape;
pub use sift_pg_agg_exec::pipe::exec::sift_agg_key_takes_nan;
pub use sift_pg_agg_exec::pipe::gate::sift_agg_gate_reads;
pub use sift_pg_agg_exec::scan::gather::{gather_rows, sift_gather_width, sift_vec_gather_nan};
pub use sift_pg_agg_exec::scan::vet::{sift_rs_agg_tid_mask, sift_rs_agg_vet_mask};
pub use sift_pg_agg_exec::two::fold::sift_rs_two_fold_arm;
pub use sift_pg_agg_exec::two::fold::sift_rs_two_fold_empty as sift_two_fold_empty;
pub use sift_pg_agg_exec::two::fold::sift_rs_two_fold_eval_spine;
pub use sift_pg_agg_exec::two::fold::sift_rs_two_fold_group as sift_two_fold_group;
pub use sift_pg_agg_exec::two::fold::sift_rs_two_fold_partials as sift_two_fold_partials;
pub use sift_pg_agg_exec::two::fold::sift_rs_two_fold_set_stream_parallel_batches as sift_two_fold_set_stream_parallel_batches;
pub use sift_pg_agg_exec::two::fold::sift_rs_two_fold_values;
pub use sift_pg_agg_exec::two::fold::{SiftRsTwoFoldMergeVecsArgs, sift_rs_two_fold_merge_vecs};
pub use sift_pg_agg_exec::two::hash::{
    sift_rs_two_hash_new, sift_two_hash_close, sift_two_hash_collid, sift_two_hash_has_match, sift_two_hash_left,
    sift_two_hash_mark_matched, sift_two_hash_nkeys, sift_two_hash_nrows, sift_two_hash_null_safe,
    sift_two_hash_row_at, sift_two_hash_spilled, sift_two_hash_spine_typid, sift_two_hash_unique_keys,
    sift_two_hash_unmatched,
};
pub use sift_pg_agg_exec::unnest::cells::sift_agg_two_fact_probe;
pub use sift_pg_agg_exec::unnest::leaf::sift_agg_unnest_cardinality;
pub use sift_pg_agg_exec::unnest::path::path_recheck_rows;
pub use sift_pg_agg_exec::unnest::plan::{
    sift_agg_elem_int_bits, sift_agg_elem_read_type, sift_un_derive_clear, sift_un_emit_row_numbers, sift_un_fn_late,
};
pub use sift_pg_agg_exec::unnest::tail::sift_un_emit_derive_ins;
pub use sift_pg_agg_exec::vexpr::expr_str::sift_vx_strview;
pub use sift_pg_agg_exec::{sift_host_alloc_huge, sift_host_current_mcxt, sift_host_realloc_huge, write_err_buf};
pub use sift_pg_agg_plan::plan::cte::leaf::{
    p_bms_add, p_bms_free, p_list_free, p_list_len, p_list_nth, p_list_nth_oid,
};
pub use sift_pg_agg_plan::plan::fuse::scope::sift_agg_fuse_detach;
pub use sift_pg_agg_plan::plan::group::genkeys::{sift_agg_genkeys_bytes, sift_agg_genkeys_datum, sift_agg_genkeys_is};
pub use sift_pg_agg_plan::plan::group::node::sift_agg_group_free;
pub use sift_pg_agg_plan::plan::group::root::sift_rs_mask_has_nan;
pub use sift_pg_agg_plan::plan::node::datum::{
    native_datum_res, sift_agg_key_generic, sift_agg_native_datum, sift_agg_result_vec_type, sift_agg_type_native,
};
pub use sift_pg_agg_plan::plan::node::pipe::exports::{
    pipe_is_pure, pipe_run_host, pipe_run_host_finish, sift_agg_pipe_semi_reset, sift_agg_vec_col,
};
pub use sift_pg_agg_plan::plan::order::bsort::{
    sift_bsort_bytes_cmp, sift_bsort_end, sift_bsort_spilled, sift_bsort_spilled_bytes,
};
pub use sift_pg_agg_plan::plan::order::bsort_cursor::{
    sift_bsort_begin_raw, sift_bsort_finish, sift_bsort_next_raw, sift_bsort_put_raw,
};
pub use sift_pg_agg_plan::plan::s1::exports::sift_agg_pgexpr_vec_type;
pub use sift_pg_agg_plan::plan::scope::col_keys::sift_member_hash_bytes;
pub use sift_pg_agg_plan::plan::scope::keymap::{
    sift_keymap_bytes, sift_keymap_collect_begin, sift_keymap_collect_end, sift_keymap_hold, sift_keymap_open,
    sift_keymap_release,
};
pub use sift_pg_agg_plan::plan::scope::route_plan::{sift_agg_scope_router, sift_agg_scope_routers_equal};
pub use sift_pg_agg_plan::plan::scope::scan_shell::sift_keymap_transient_n;
pub use sift_pg_agg_plan::plan::scope::union_probe::{
    OpenProbe, covers_sorted as sift_agg_scope_union_probe_covers_sorted,
    has_via_key as sift_agg_scope_union_probe_has_via_key, open_probe as sift_agg_scope_union_probe_open,
    sift_agg_scope_union_probe_close,
};
pub use sift_pg_agg_plan::plan::star::host::key_filters::sift_agg_star_add_key_filters;
pub use sift_pg_agg_plan::plan::star::lazy::exec::{sift_star_lazy_same, sift_star_lazy_same_pay};
pub use sift_pg_agg_plan::plan::star::probe::{
    sift_star_apply, sift_star_gather_bits, sift_star_gather_str, sift_star_probe_key,
};
pub use sift_pg_agg_plan::plan::star::probe_batch::sift_rs_star_probe;
pub use sift_pg_agg_plan::plan::star::push::sift_star_push;
pub use sift_pg_agg_plan::plan::star::run_exports::{
    sift_agg_star_close, sift_agg_star_joins_none, sift_agg_star_scan_end,
};
pub use sift_pg_agg_plan::plan::unnest::cursor::{sift_unnest_done, sift_unnest_expand};
pub use sift_pg_agg_plan::plan::unnest::elements::sift_agg_elem_null_cast_raises;
pub use sift_pg_agg_plan::plan::unnest::pairs::sift_un_late_row_gate;
pub use sift_pg_agg_plan::plan::unnest::pairs_emit::sift_un_pair_buf_free;
pub use sift_pg_agg_plan::plan::unnest::path_filter::sift_agg_unnest_path_bounds;
pub use sift_pg_agg_plan::plan::unnest::test_eval::{sift_agg_elem_eval_cols, sift_agg_elem_eval_pg};
pub use sift_pg_agg_plan_cold::plan::maint::entry::sift_index_quarantined;
pub use sift_pg_agg_plan_cold::plan::maint::inspect::{
    SiftMaintHistoryNoteStepArgs, sift_maint_history_note_step, sift_maint_rel_obs_note_run,
    sift_maint_rel_obs_note_synced, sift_maint_rel_obs_note_trigger, sift_maint_rel_obs_synced_ver,
};
pub use sift_pg_agg_plan_cold::plan::maint::scheduler::sift_maint_workers_disabled;
pub use sift_pg_agg_plan_cold::plan::quarantine::orch::{sift_index_known_out, sift_quarantine_planned};
pub use sift_pg_col::am::tramps_c::{sift_col_options_preagg, sift_ixscan_end};
pub use sift_pg_col::compress::sift_colz_cctx_release;
pub use sift_pg_col::gran::tramps_b::{
    sift_granule_array_layout, sift_granule_chunk_len, sift_granule_f8, sift_granule_ints, sift_granule_nonnull_rows,
    sift_granule_open_part, sift_granule_point_f8, sift_granule_point_ints, sift_granule_point_strs,
    sift_granule_str_codes, sift_granule_strs, sift_granule_tags, sift_part_dict_load, sift_part_dicts_verify,
    sift_part_granule_dir, sift_part_read_granule, sift_part_read_granule_into, sift_part_read_nonnull_rows,
    sift_part_read_tstride,
};
pub use sift_pg_col::scope::tramps::{sift_scope_pairs_multiset, sift_scope_time_leaf};
pub use sift_pg_table::cd::api_io::{sift_col_delta_part_att_bloom, sift_col_delta_read_captured_chain};
pub use sift_pg_table::col::dict::{sift_cdict_create, sift_cdict_find};
pub use sift_pg_table::col_am::preds::{sift_col_preds_keep, sift_rs_col_key_preds};
pub use sift_pg_table::f2::api_cache::sift_tbl_f2_vis_begin;
pub use sift_pg_table::types::sift_host_mcxt_register_cb;
sift_pg_base::host_table! {
F2ScopeHost;
rs_unsafe fn sift_agg_pgexpr_item(s: *const CSiftAggSpec, d: *const CSiftAggDerive, out: *mut CSiftAggPgItem);
rs_safe fn sift_agg_preagg_fn_map(fn_id: u32) -> bool;
rs_safe fn sift_agg_preagg_fn_ok(fn_id: u32) -> bool;
rs_safe fn sift_agg_preagg_month_start_date(month_id: i32) -> Option<i32>;
rs_unsafe fn sift_agg_preagg_visible_parts(heap: &HostRel, base: &HostRel, snap: Option<&HostSnap>, plan: Option<core::ptr::NonNull<sift_pg_f2_storage::storage::root::cache::CSiftPlanSnapshot>>, att_bloom: u64) -> Result<(CSiftPreaggVisibleParts, Option<core::ptr::NonNull<sift_pg_f2_storage::storage::root::cache::CSiftPlanSnapshot>>), sift_host::SiftError>;
c_unsafe fn sift_agg_vis_free(m: *mut AggVisMap);
rs_unsafe fn sift_agg_vis_open(m: *mut sift_abi::handles::AggVisMap, v: *mut sift_abi::handles::SiftAggVet, index: Option<&HostRel>);
rs_unsafe fn sift_agg_vis_part(m: *mut AggVisMap, d: *const sift_pg_base::abi::CSiftPartDesc);
c_unsafe fn sift_agg_vis_part_visible(m: *mut AggVisMap, v: *const sift_abi::handles::SiftAggVet, d: *const sift_pg_base::abi::CSiftPartDesc) -> bool;
rs_unsafe fn sift_cache_cx_bytes(cx: *mut HostMemCtx) -> usize;
c_unsafe fn sift_cache_register(kind: *const CCacheKind);
c_unsafe fn sift_cache_room(need: usize) -> bool;
c_safe fn sift_cache_tick() -> u64;
c_safe fn sift_col_int_datum(typid: u32, d: usize, out: Option<&mut i64>) -> bool;
rs_unsafe fn sift_conn_has(k: &SiftConnKeysC, key: i64) -> bool;
rs_unsafe fn sift_conn_keys_free(k: &mut SiftConnKeysC);
rs_safe fn sift_conn_why_name(why: c_int) -> *const c_char;
c_unsafe fn sift_errctx_pop(ctx: *mut sift_pg_base::abi::engine::CErrCtx);
c_unsafe fn sift_errctx_push(ctx: *mut sift_pg_base::abi::engine::CErrCtx, relid: u32);
rs_unsafe fn sift_f2_agg_dict_resolve_cached(cache_dict: &mut usize, cache_gen: &mut u64, cache_code: &mut u32, dict: &sift_pg_base::abi::sift_types::SiftGranuleDict, gen_id: u64, name: &[u8]) -> u32;
c_safe fn sift_f2_pace_pay();
rs_unsafe fn sift_f2_pull_stats(p: *const c_void) -> *const c_void;
c_safe fn sift_f2_step_budget() -> u64;
c_unsafe fn sift_f2_store_attr_leaves(s: *const c_void, att: c_int) -> c_int;
rs_safe fn sift_with_api_rel(relid: u32, lock: c_int, f: &mut dyn FnMut(&HostRel, u32, u16) -> Result<(), sift_host::SiftError>) -> Result<(), sift_host::SiftError>;
c_unsafe fn sift_api_check_desc(desc: *mut sift_abi::PgTupleDesc, types: *const u32, nmin: c_int, ncols: c_int);
c_unsafe fn sift_horizon_read_guard(index: *mut HostRel) -> bool;
c_unsafe fn sift_horizon_read_unguard(index: *mut HostRel, guarded: bool);
c_unsafe fn sift_horizon_vacuum_read_begin(index: *mut HostRel);
c_unsafe fn sift_horizon_vacuum_read_pin(index: Option<&HostRel>);
c_unsafe fn sift_horizon_vacuum_read_end(index: *mut HostRel);
#[cfg(feature = "testing")]
rs_safe fn sift_resolve_resource_id(phase: &[u8], id: &[u8]) -> Option<usize>;
#[cfg(feature = "testing")]
rs_safe fn sift_inc_resource_visit(rid: usize);
rs_unsafe fn sift_horizon_vacuum_reading(index: &HostRel) -> Result<bool, sift_host::SiftError>;
c_safe fn sift_maint_aux_workers(change: c_int);
c_safe fn sift_maint_clear_job_err(rel: u32, kind: u32);
c_safe fn sift_maint_here_available() -> bool;
rs_safe fn sift_maint_note_derived_building(rel: u32, is_scope: bool);
rs_safe fn sift_maint_objects(bytes: u64);
rs_safe fn sift_maint_page_write_cost(rel: Option<&HostRel>, pages: u64) -> u64;
rs_safe fn sift_maint_set_phase(phase: u32);
rs_safe fn sift_maint_skip(why: u32);
c_safe fn sift_maint_stage(phase: u32, done: u64, total: u64);
c_safe fn sift_maint_standby_blocks_tail() -> bool;
c_safe fn sift_maint_standby_streams() -> bool;
c_safe fn sift_maint_step_active() -> bool;
c_safe fn sift_maint_step_bytes() -> u64;
rs_safe fn sift_maint_step_can_reserve_since(budget: u64, bytes: u64, indivisible: bool, started: u64) -> bool;
c_safe fn sift_maint_step_can_write_est(budget: u64, bytes: u64, indivisible: bool) -> bool;
c_safe fn sift_maint_step_can_write_since(budget: u64, bytes: u64, indivisible: bool, started: u64) -> bool;
rs_safe fn sift_maint_step_cap_yield() -> bool;
c_safe fn sift_maint_step_lock_waiter() -> bool;
c_safe fn sift_maint_step_spent(budget: u64) -> bool;
rs_safe fn sift_maint_step_watch_rel(relid: u32);
c_safe fn sift_maint_worker_options(rel: Option<&HostRel>) -> bool;
c_unsafe fn sift_mem_allocset_create(parent: *mut HostMemCtx, name: *const c_char) -> *mut sift_abi::HostMemCtx;
c_unsafe fn sift_mem_alloc(t: *mut sift_pg_base::abi::engine::CMemTracker, cx: *mut HostMemCtx, sz: usize) -> *mut c_void;
c_unsafe fn sift_mem_allocset_exact_create(parent: *mut HostMemCtx, name: *const c_char) -> *mut sift_abi::HostMemCtx;
c_safe fn sift_mem_budget_bytes(cls: i32, nparticipants: i32, noperators: i32) -> usize;
c_unsafe fn sift_mem_delete_release(cx: *mut HostMemCtx);
c_unsafe fn sift_mem_end(t: *mut sift_pg_base::abi::engine::CMemTracker);
c_unsafe fn sift_mem_init(t: *mut sift_pg_base::abi::engine::CMemTracker, name: *const c_char, parent_cx: *mut HostMemCtx, create_child: bool, cls: c_int, np: c_int, no: c_int);
c_unsafe fn sift_mem_init_sub(t: *mut sift_pg_base::abi::engine::CMemTracker, name: *const c_char, cx: *mut HostMemCtx, owns_cx: bool, slice_bytes: usize);
c_safe fn sift_mem_par_budget(cls: i32, nparticipants: i32, noperators: i32) -> usize;
c_unsafe fn sift_mem_pressure(t: *mut sift_pg_base::abi::engine::CMemTracker, exact: bool) -> i32;
#[cfg(feature = "testing")]
rs_unsafe fn sift_memtrack_note(t_ptr: *mut c_void, used: usize);
c_safe fn sift_mem_raw_bytes(cls: i32) -> usize;
c_unsafe fn sift_mem_rebase(t: *mut sift_pg_base::abi::engine::CMemTracker);
c_unsafe fn sift_mem_reset_release(cx: *mut HostMemCtx);
c_unsafe fn sift_mem_shared_pressure(t: *const sift_pg_base::abi::engine::CMemTracker) -> i32;
rs_safe fn sift_mem_sort_kb(want_kb: i32) -> i32;
c_safe fn sift_mem_trim_os();
c_unsafe fn sift_mem_used(t: *mut sift_pg_base::abi::engine::CMemTracker) -> usize;
c_unsafe fn sift_mem_would_exceed(t: *mut sift_pg_base::abi::engine::CMemTracker, extra: usize) -> bool;
c_unsafe fn sift_meta_is_f2(rel: *mut HostRel) -> bool;
c_unsafe fn sift_meta_memo_inval(rel: *mut HostRel);
c_unsafe fn sift_meta_resolve_minor(rel: *mut HostRel) -> u16;
rs_safe fn sift_pacer_defer(tier: u32, rel: u32) -> bool;
c_unsafe fn sift_par_barrier_arrive(m: *mut sift_pg_base::abi::engine::CParMember, ev: u32) -> bool;
c_unsafe fn sift_par_barrier_await(m: *mut sift_pg_base::abi::engine::CParMember, np: c_int, ev: u32);
c_unsafe fn sift_par_barrier_finish(m: *mut sift_pg_base::abi::engine::CParMember);
c_unsafe fn sift_par_barrier_init(b: *mut sift_abi::handles::SiftParBarrier);
c_unsafe fn sift_par_barrier_join(m: *mut sift_pg_base::abi::engine::CParMember, b: *mut sift_abi::handles::SiftParBarrier, pcxt: *mut sift_pg_sys::pg::ParallelContext);
c_unsafe fn sift_par_barrier_lead(m: *mut sift_pg_base::abi::engine::CParMember, ev: u32);
c_unsafe fn sift_par_barrier_leave(m: *mut sift_pg_base::abi::engine::CParMember);
c_unsafe fn sift_par_end(ldr: *mut HostParallelLeader);
c_safe fn sift_par_pool_drain();
c_unsafe fn sift_par_pool_start(nthreads: c_int, fn_ptr: SiftParJobFn, stop_ptr: SiftParStopFn, ctx: *mut c_void);
c_safe fn sift_par_pool_threads() -> c_int;
c_unsafe fn sift_par_wait(ldr: *mut HostParallelLeader);
c_unsafe fn sift_par_worker_begin(w: *mut sift_abi::handles::SiftParWorker, toc: *mut c_void);
c_unsafe fn sift_par_worker_end(w: *mut sift_abi::handles::SiftParWorker);
rs_safe fn sift_pin_cache_bytes(c: &SiftPinCache) -> usize;
rs_safe fn sift_pin_cache_claim(c: &mut SiftPinCache) -> *mut SiftCacheSlot;
rs_safe fn sift_pin_cache_drop(c: &mut SiftPinCache, s: &mut SiftCacheSlot);
rs_safe fn sift_pin_cache_drop_all(c: &mut SiftPinCache);
rs_unsafe fn sift_pin_cache_drop_if(c: &mut SiftPinCache, hit: unsafe extern "C" fn(*const SiftCacheSlot, *const c_void) -> bool, arg: *const c_void);
c_safe fn sift_pin_cache_evict_one(ctx: Option<&mut SiftPinCache>) -> bool;
rs_safe fn sift_pin_cache_fill(c: &mut SiftPinCache, s: &mut SiftCacheSlot, cx: *mut HostMemCtx);
c_safe fn sift_pin_cache_oldest(ctx: Option<&SiftPinCache>) -> u64;
rs_safe fn sift_pin_cache_pin(c: &mut SiftPinCache, s: &mut SiftCacheSlot, reader: &HostMemCtx) -> *mut SiftCachePin;
rs_unsafe fn sift_pin_cache_replace(c: &mut SiftPinCache, same: unsafe extern "C" fn(*const SiftCacheSlot, *const c_void) -> bool, key: *const c_void) -> *mut SiftCacheSlot;
rs_safe fn sift_pin_cache_touch(c: &mut SiftPinCache, s: &mut SiftCacheSlot);
rs_safe fn sift_pin_cache_unpin(pin: Option<&mut SiftCachePin>);
rs_safe fn sift_pin_cache_victim(c: &SiftPinCache) -> *mut SiftCacheSlot;
c_unsafe fn sift_preagg_stored_candidates(heap: *mut HostRel, preferred: u32, veto: *const sift_abi::PgList) -> *mut sift_abi::PgList;
c_unsafe fn sift_preagg_stored_close(stored: *mut CSiftPreaggStored);
rs_unsafe fn sift_preagg_stored_ensure_ledger(stored: *mut CSiftPreaggStored) -> bool;
c_unsafe fn sift_preagg_stored_open(stored: *mut CSiftPreaggStored, heap: *mut HostRel, base: *mut sift_abi::HostRel, indexoid: u32, fact_quals: *const sift_abi::PgList, group_leaf: c_int) -> bool;
c_unsafe fn sift_preagg_stored_part(stored: *mut CSiftPreaggStored, desc: *const SiftPartDesc) -> *const crate::f2::preagg::derived::abi::SiftDerivedRecord;
c_unsafe fn sift_progress_begin(index: *mut HostRel, job: i32) -> bool;
c_unsafe fn sift_progress_build(rel: *mut HostRel, index: *mut HostRel, phase: *const c_char);
c_safe fn sift_progress_build_count(done: u64, total: u64);
c_safe fn sift_progress_build_end();
c_safe fn sift_progress_build_inputs(published: u64, remaining: u64);
c_safe fn sift_progress_build_mem(mem_bytes: u64, mem_budget: u64, spills: u64);
c_unsafe fn sift_progress_build_phase(phase: *const c_char, total: u64);
rs_safe fn sift_progress_build_refresh(t: &crate::f2::preagg::derived_plan_api::CRefreshTelemetry);
c_safe fn sift_progress_build_rows(rows: u32);
c_safe fn sift_progress_build_unit();
rs_safe fn sift_progress_checkpoint();
c_safe fn sift_progress_end_more(began: bool, more: bool);
rs_safe fn sift_progress_in_build() -> bool;
rs_unsafe fn sift_progress_subphase(subphase: &core::ffi::CStr);
rs_unsafe fn sift_r3_pg_list_append_in(cx: *mut HostMemCtx, list: *mut PgList, elem: *mut c_void, err: *mut SiftErrBuf) -> *mut PgList;
rs_unsafe fn sift_r3_rs_f2_store_bind_quals(rel: *mut HostRel, store: *const sift_pg_table::types::CSiftF2Store, q: *mut CSiftStoreQuals, econtext: *mut sift_abi::PgExprContext) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_r3_rs_f2_store_compile_quals(rel: *mut HostRel, store: *const sift_pg_table::types::CSiftF2Store, quals: *const sift_abi::PgList, jsonqual: *mut c_void, cx: *mut HostMemCtx, out: *mut CSiftStoreQuals) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_r3_rs_pull_begin(rel: &HostRel, snap: *mut HostSnap, spec: &CSiftF2PullSpec) -> Result<*mut c_void, sift_host::SiftError>;
rs_unsafe fn sift_r3_rs_pull_begin_units(index: &HostRel, snap: *mut HostSnap, spec: &CSiftF2PullSpec, staged: Option<&sift_abi::HostPendingIndex>) -> Result<*mut c_void, sift_host::SiftError>;
rs_unsafe fn sift_r3_rs_pull_end(p: *mut c_void) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_r3_rs_pull_next(p: *mut c_void) -> Result<*const CSiftF2ExtBatch, sift_host::SiftError>;
rs_unsafe fn sift_r3_rs_pull_payload(p: *mut c_void, i: c_int, row: u16) -> Result<(*const c_char, u32), sift_host::SiftError>;
rs_unsafe fn sift_r3_rs_pull_tag(p: *mut c_void, i: c_int, row: u16) -> Result<u8, sift_host::SiftError>;
rs_unsafe fn sift_r3_rs_pull_unit(p: *mut c_void, ref_p: *const c_void, first: u32, n: u32) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_rs_map_preagg_begin(u: *mut sift_abi::handles::UnRun) -> Result<*mut sift_abi::handles::SiftAggMapPreagg, sift_host::SiftError>;
rs_unsafe fn sift_rs_map_preagg_cover(m: *mut sift_abi::handles::SiftAggMapPreagg, snap: *mut HostSnap) -> Result<(*const u64, c_int, *const c_void), sift_host::SiftError>;
rs_unsafe fn sift_rs_map_preagg_end(m: *mut sift_abi::handles::SiftAggMapPreagg) -> Result<(), sift_host::SiftError>;
c_unsafe fn sift_rs_map_preagg_try_granule(m: *mut sift_abi::handles::SiftAggMapPreagg, o: &GranuleOffer<'_>, out: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
rs_unsafe fn sift_rs_par_run(cfg: &CParCfg, ops: &CParOps, ctx: *mut c_void, arenas: *mut CParArenas) -> Result<ParEnd, sift_host::SiftError>;
rs_unsafe fn sift_rs_r3_cache_adopt_in(cx: *mut HostMemCtx, parent_in: *mut HostMemCtx, err: *mut SiftErrBuf) -> SiftStatus;
rs_unsafe fn sift_rs_r3_cache_commit(out_ok: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
rs_unsafe fn sift_rs_r3_cache_room(need: usize, out_ok: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
rs_unsafe fn sift_rs_r3_mem_init(t: *mut sift_pg_base::abi::engine::CMemTracker, name: *const c_char, parent_cx: *mut HostMemCtx, create_child: bool, cls: i32, nparticipants: i32, noperators: i32, err: *mut SiftErrBuf) -> SiftStatus;
rs_safe fn sift_snap_vis_bytes(snap: Option<&HostSnap>) -> usize;
rs_unsafe fn sift_snap_vis_copy(snap: *const HostSnap, xids: *mut u32) -> sift_pg_base::abi::engine::SiftSnapVisKey;
rs_safe fn sift_snap_vis_equal(k: Option<&sift_pg_base::abi::engine::SiftSnapVisKey>, snap: Option<&HostSnap>) -> bool;
c_safe fn sift_vacuum_maint_snap(latest: bool) -> *mut HostSnap;
c_safe fn sift_vacuum_rewrite_cap() -> u64;
rs_safe fn sift_vacuum_snapshot_blocked() -> bool;
c_safe fn sift_worker_paced() -> bool;
c_unsafe fn sift_xid_cache_init(c: *mut CXidCache, snap: *mut HostSnap);
c_unsafe fn sift_xid_horizon_init(c: *mut CXidHorizonCache, horizon: sift_pg_core::sys::common::CFullTransactionId);
c_unsafe fn sift_xid_horizon_status(c: *mut CXidHorizonCache, xid: u32) -> i32;
rs_unsafe fn vqual_compile_inner(spec: &CSiftAggSpec, o: &GranuleOffer<'_>) -> Result<Option<core::ptr::NonNull<CSiftPreaggVqual>>, sift_host::SiftError>;
c_unsafe fn sift_col_values_datum(def: *const sift_pg_f2_storage::storage::l0::zone_verdict::SiftColDef, typid: u32, typlen: i16, typbyval: bool, v: *const sift_pg_f2_storage::storage::l0::zone_verdict::SiftColValue, cx: *mut HostMemCtx) -> usize;
c_safe fn sift_inspect_maintain_table_acl(rel: Option<&HostRel>);
c_unsafe fn sift_refuse_partitioned_index(partitioned: bool, name: *const c_char);
c_unsafe fn sift_inspect_require_ready(index: *mut HostRel);
c_unsafe fn sift_errctx_push_diagnostic(ctx: *mut sift_pg_base::abi::engine::CErrCtx, relid: u32);
rs_unsafe fn sift_check_step(ck: *mut c_void, segment: u64, step: unsafe extern "C" fn(*mut c_void), arg: *mut c_void) -> bool;
c_safe fn sift_api_ratio(num: u64, den: u64) -> usize;
c_safe fn sift_api_percent(part: u64, whole: u64) -> usize;
c_safe fn sift_par_enter(concurrent: bool) -> *mut HostParallelLeader;
c_unsafe fn sift_par_setup(ldr: *mut HostParallelLeader, worker: *const c_char, nworkers: c_int, shared_size: usize, parts_size: usize, snapshot: *mut HostSnap) -> bool;
c_unsafe fn sift_par_launch(ldr: *mut HostParallelLeader, what: *const c_char, index: *mut HostRel, nworkers: c_int, phase: *mut sift_pg_base::abi::engine::CParMember) -> bool;
#[cfg(feature = "testing")]
c_safe fn sift_crash_point(cp: i32);
}
