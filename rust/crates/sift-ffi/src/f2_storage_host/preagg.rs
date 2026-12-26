use sift_pg_f2_storage::host::PreaggHost;
pub(super) const PREAGG_HOST: PreaggHost = PreaggHost {
    record_payload_range: crate::f2::preagg::api::abi::record_payload_range,
    sift_preagg_gran_read: crate::f2::preagg::api::engine_v2::sift_preagg_gran_read,
    sift_preagg_part_open: crate::f2::preagg::api::engine_v2::sift_preagg_part_open,
    sift_preagg_v2_add_granule: crate::f2::preagg::api::engine_v2::sift_preagg_v2_add_granule,
    sift_preagg_v2_finish_ng: crate::f2::preagg::api::engine_v2::sift_preagg_v2_finish_ng,
    sift_preagg_v2_grow: crate::f2::preagg::api::engine_v2::sift_preagg_v2_grow,
    sift_preagg_cell_merge: crate::f2::preagg::api::delta_merge::sift_preagg_cell_merge,
    sift_preagg_v2_begin: crate::f2::preagg::api::stream_img::sift_preagg_v2_begin,
    sift_preagg_v2_cube_granule: crate::f2::preagg::api::stream_img::sift_preagg_v2_cube_granule,
    f2c_phase_visit: crate::f2::preagg::common::f2c_phase_visit,
    format_24_ext_write_allowed: crate::f2::preagg::common::format_24_ext_write_allowed,
    sift_manifest_read_parts: crate::f2::preagg::common::sift_manifest_read_parts,
    sift_uncommitted_guard_track_part: crate::f2::preagg::common::sift_uncommitted_guard_track_part,
    sift_preagg_cube_declared: crate::f2::preagg::decl::sift_preagg_cube_declared,
    sift_preagg_decl_dim: crate::f2::preagg::decl::sift_preagg_decl_dim,
    sift_preagg_decl_distinct: crate::f2::preagg::decl::sift_preagg_decl_distinct,
    sift_derived_progress_carried: crate::f2::preagg::derived_budget::sift_derived_progress_carried,
    sift_drop_add_tally: crate::f2::preagg::derived_check::sift_drop_add_tally,
    sift_drop_flag_parts: crate::f2::preagg::derived_check::sift_drop_flag_parts,
    sift_drop_newest_xid: crate::f2::preagg::derived_check::sift_drop_newest_xid,
    sift_drop_unique_granules: crate::f2::preagg::derived_check::sift_drop_unique_granules,
    sift_drop_vm_ranges: crate::f2::preagg::derived_check::sift_drop_vm_ranges,
    sift_derived_range_has_dirty: crate::f2::preagg::derived_dirty::sift_derived_range_has_dirty,
    record_range_slice: crate::f2::preagg::derived_ledger_api::record_range_slice,
    sift_derived_append: crate::f2::preagg::derived_ledger_api::sift_derived_append,
    sift_derived_append_carried: crate::f2::preagg::derived_ledger_api::sift_derived_append_carried,
    sift_derived_carry_records: crate::f2::preagg::derived_ledger_api::sift_derived_carry_records,
    sift_derived_get: crate::f2::preagg::derived_ledger_api::sift_derived_get,
    sift_derived_granule_record: crate::f2::preagg::derived_ledger_api::sift_derived_granule_record,
    sift_derived_lower: crate::f2::preagg::derived_ledger_api::sift_derived_lower,
    sift_derived_next_record: crate::f2::preagg::derived_ledger_api::sift_derived_next_record,
    sift_derived_record: crate::f2::preagg::derived_ledger_api::sift_derived_record,
    sift_preagg_distinct_unpack: crate::f2::preagg::distinct::sift_preagg_distinct_unpack,
    sift_preagg_distinct_remap: crate::f2::preagg::distinct_write::sift_preagg_distinct_remap,
    sift_pag_plan_derived: crate::f2::preagg::elem_map::sift_pag_plan_derived,
    pg_memctx_switch: crate::f2::preagg::inline_compat::pg_memctx_switch,
    sift_derived_cache_close: crate::f2::preagg::lookup_cache_rs::sift_derived_cache_close,
    sift_derived_cache_entity: crate::f2::preagg::lookup_cache_rs::sift_derived_cache_entity,
    sift_derived_cache_prefetch_entities:
        crate::f2::preagg::lookup_cache_rs::sift_derived_cache_prefetch_entities,
    sift_gran_deps_add_fk: crate::f2::preagg::lookup_deps::sift_gran_deps_add_fk,
    sift_gran_deps_add_map: crate::f2::preagg::lookup_deps::sift_gran_deps_add_map,
    sift_gran_deps_finish: crate::f2::preagg::lookup_deps::sift_gran_deps_finish,
    sift_lookup_spec_sig: crate::f2::preagg::lookup_deps::sift_lookup_spec_sig,
    sift_map_key_hash: crate::f2::preagg::lookup_deps::sift_map_key_hash,
    sift_deps_sec_validate_header:
        crate::f2::preagg::lookup_deps_sec::sift_deps_sec_validate_header,
    sift_derived_list_dirty_view: crate::f2::preagg::lookup_host_rs::sift_derived_list_dirty_view,
    sift_derived_list_mvcc_ok: crate::f2::preagg::lookup_host_rs::sift_derived_list_mvcc_ok,
    sift_derived_list_prepare: crate::f2::preagg::lookup_host_rs::sift_derived_list_prepare,
    sift_derived_list_unlock: crate::f2::preagg::lookup_host_rs::sift_derived_list_unlock,
    sift_derived_list_view_end: crate::f2::preagg::lookup_host_rs::sift_derived_list_view_end,
    sift_host_lookup_base_part_pruned:
        crate::f2::preagg::lookup_host_rs::sift_host_lookup_base_part_pruned,
    sift_host_lookup_begin_open: crate::f2::preagg::lookup_host_rs::sift_host_lookup_begin_open,
    sift_host_lookup_cache_meta: crate::f2::preagg::lookup_host_rs::sift_host_lookup_cache_meta,
    sift_host_lookup_cache_reset_scratch:
        crate::f2::preagg::lookup_host_rs::sift_host_lookup_cache_reset_scratch,
    sift_host_lookup_schema_date_col:
        crate::f2::preagg::lookup_host_rs::sift_host_lookup_schema_date_col,
    sift_host_lookup_spec_cache: crate::f2::preagg::lookup_host_rs::sift_host_lookup_spec_cache,
    sift_host_lookup_spec_dirty_view:
        crate::f2::preagg::lookup_host_rs::sift_host_lookup_spec_dirty_view,
    sift_lookup_deps_note_written: crate::f2::preagg::lookup_host_rs::sift_lookup_deps_note_written,
    sift_lookup_granule_current_rdep:
        crate::f2::preagg::lookup_rdep::sift_lookup_granule_current_rdep,
    sift_lookup_rdep_dirty_granules:
        crate::f2::preagg::lookup_rdep::sift_lookup_rdep_dirty_granules,
    sift_derived_list_close: crate::f2::preagg::lookup_read_api::sift_derived_list_close,
    sift_derived_list_granule_dependent:
        crate::f2::preagg::lookup_read_api::sift_derived_list_granule_dependent,
    sift_derived_list_load_deps: crate::f2::preagg::lookup_read_api::sift_derived_list_load_deps,
    sift_derived_list_matches_view:
        crate::f2::preagg::lookup_read_api::sift_derived_list_matches_view,
    sift_derived_list_open: crate::f2::preagg::lookup_read_api::sift_derived_list_open,
    sift_derived_list_open_plan: crate::f2::preagg::lookup_read_api::sift_derived_list_open_plan,
    sift_derived_list_raw_cube: crate::f2::preagg::lookup_read_api::sift_derived_list_raw_cube,
    sift_derived_list_refs_match: crate::f2::preagg::lookup_read_api::sift_derived_list_refs_match,
    sift_lookup_route_validate_header:
        crate::f2::preagg::lookup_route::sift_lookup_route_validate_header,
    sift_plan_budget_charge: crate::f2::preagg::lookup_route::sift_plan_budget_charge,
    sift_derived_base_has_derived:
        crate::f2::preagg::pdl_pg::derived_am::sift_derived_base_has_derived,
    sift_derived_request_for_base:
        crate::f2::preagg::pdl_pg::derived_am::sift_derived_request_for_base,
    sift_derived_base_oid: crate::f2::preagg::pdl_pg::derived_bind::sift_derived_base_oid,
    sift_derived_has_preagg: crate::f2::preagg::pdl_pg::derived_bind::sift_derived_has_preagg,
    sift_host_derived_corrupt: crate::f2::preagg::pdl_pg::lookup_core::sift_host_lookup_corrupt,
    sift_host_derived_seg_corrupt:
        crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_seg_corrupt,
    sift_derived_list_decode: crate::f2::preagg::pdl_pg::lookup_core::sift_derived_list_decode,
    sift_host_lookup_seg_corrupt:
        crate::f2::preagg::pdl_pg::lookup_core::sift_host_lookup_seg_corrupt,
    sift_host_lookup_unavailable_cache:
        crate::f2::preagg::pdl_pg::lookup_core::sift_host_lookup_unavailable_cache,
    sift_derived_cache_prefetch_fks:
        crate::f2::preagg::pdl_pg::lookup_core::sift_derived_cache_prefetch_fks,
    sift_derived_str_hash: crate::f2::preagg::pdl_pg::lookup_core::sift_derived_str_hash,
    sift_host_lookup_begin_for_index:
        crate::f2::preagg::pdl_pg::lookup_core::sift_host_lookup_begin_for_index,
    sift_list_lookup_option: crate::f2::preagg::pdl_pg::lookup_ddl::sift_list_lookup_option,
    sift_derived_cache_probe: crate::f2::preagg::pdl_pg::lookup_probe::sift_derived_cache_probe,
    sift_f2c_current_mem_ctx: crate::f2::preagg::pdl_pg::preagg_core::sift_f2c_current_mem_ctx,
    sift_f2c_limit_preagg_off_max:
        crate::f2::preagg::pdl_pg::preagg_core::sift_f2c_limit_preagg_off_max,
    sift_r3_chunk_ctx: crate::f2::preagg::pdl_pg::preagg_core::sift_r3_chunk_ctx,
    sift_r3_memctx_delete: crate::f2::preagg::pdl_pg::preagg_core::sift_r3_memctx_delete,
    sift_r3_memctx_switch: crate::f2::preagg::pdl_pg::preagg_core::sift_r3_memctx_switch,
    sift_derived_list_stamps_current:
        crate::f2::preagg::pdl_pg::preagg_core::sift_derived_list_stamps_current,
    sift_preagg_index_granularity:
        crate::f2::preagg::pdl_pg::preagg_core::sift_preagg_index_granularity,
    #[cfg(feature = "testing")]
    sift_test_lookup_reverse_cubes:
        crate::f2::preagg::pdl_pg::test_sql::sift_test_lookup_reverse_cubes,
    sift_preagg_basic_plan: crate::f2::preagg::plan::sift_preagg_basic_plan,
    sift_preagg_v2_plan: crate::f2::preagg::plan::sift_preagg_v2_plan,
    sift_proj_columns_of_store: crate::f2::preagg::proj_build::sift_proj_columns_of_store,
    sift_proj_layout_width: crate::f2::preagg::proj_build::sift_proj_layout_width,
    sift_proj_part_spec: crate::f2::preagg::proj_build::sift_proj_part_spec,
    sift_preagg_cube_nulls: crate::f2::preagg::soa_pack::sift_preagg_cube_nulls,
    sift_preagg_soa_gran_pack: crate::f2::preagg::soa_pack::sift_preagg_soa_gran_pack,
    sift_preagg_soa_should_use: crate::f2::preagg::soa_pack::sift_preagg_soa_should_use,
    sift_preagg_v2_assemble: crate::f2::preagg::soa_pack::sift_preagg_v2_assemble,
    sift_preagg_v2_assemble_packed: crate::f2::preagg::soa_pack::sift_preagg_v2_assemble_packed,
    #[cfg(feature = "testing")]
    record_decode_blocks: crate::f2::preagg::soa_read::record_decode_blocks,
    #[cfg(feature = "testing")]
    record_soa_decode_phase: crate::f2::preagg::soa_read::record_soa_decode_phase,
    sift_preagg_soa_gran_unpack_into: crate::f2::preagg::soa_read::sift_preagg_soa_gran_unpack_into,
    sift_preagg_soa_gran_unpack_projected:
        crate::f2::preagg::soa_read::sift_preagg_soa_gran_unpack_projected,
    sift_preagg_copy_sketches: crate::f2::preagg::v2_join::sift_preagg_copy_sketches,
    sift_preagg_same_cube: crate::f2::preagg::v2_join::sift_preagg_same_cube,
    sift_preagg_v2_bytes_fit: crate::f2::preagg::v2_join::sift_preagg_v2_bytes_fit,
    sift_preagg_v2_cells_fit: crate::f2::preagg::v2_join::sift_preagg_v2_cells_fit,
};
