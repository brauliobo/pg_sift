use crate::shared::*;
use core::ffi::{c_char, c_int, c_void};
use sift_abi::{
    HostMaintTable, HostMemCtx, HostParallelLeader, HostRel, HostSnap, PgList, SiftErrBuf,
    SiftStatus,
};
pub use sift_pg_f2_storage::manifest::col_delta::cd_att_bit;
pub use sift_pg_f2_storage::manifest::col_delta::chain::sift_col_delta_chain_free;
pub use sift_pg_f2_storage::manifest::col_delta_idx::patch_next;
pub use sift_pg_f2_storage::manifest::col_delta_overlay::iter::sift_col_delta_find_row;
pub use sift_pg_f2_storage::manifest::col_delta_overlay::iter::sift_col_delta_gran_map;
pub use sift_pg_f2_storage::manifest::col_delta_overlay::iter::sift_col_delta_patches_all;
pub use sift_pg_f2_storage::manifest::col_delta_overlay::iter::sift_col_delta_patches_of;
pub use sift_pg_f2_storage::manifest::col_delta_types::col_kind;
pub use sift_pg_f2_storage::manifest::core_f2::sift_manifest_publish_unlock;
pub use sift_pg_f2_storage::manifest::core_io::sift_page_seal;
pub use sift_pg_f2_storage::manifest::fm::sift_r3_cache_delete_context;
pub use sift_pg_f2_storage::manifest::fm_entry::sift_cdi_patch_granule;
pub use sift_pg_f2_storage::manifest::fm_entry::sift_cdi_resize_elem_arr;
pub use sift_pg_f2_storage::manifest::fm_entry::sift_cdi_schema_parent;
pub use sift_pg_f2_storage::manifest::fm_entry::sift_cdi_walk_group;
pub use sift_pg_f2_storage::manifest::fsm::entry::sift_fsm_effective_high_water;
pub use sift_pg_f2_storage::manifest::fsm::entry::sift_fsm_is_meta_block;
pub use sift_pg_f2_storage::manifest::fsm::entry::sift_fsm_meta_short_below;
pub use sift_pg_f2_storage::manifest::fsm::entry::sift_fsm_meta_used_from;
pub use sift_pg_f2_storage::manifest::fsm::entry::sift_fsm_move_meta_below;
pub use sift_pg_f2_storage::manifest::fsm::entry::sift_fsm_rehome_lists;
pub use sift_pg_f2_storage::manifest::fsm::entry::sift_fsm_reusable_blocks;
pub use sift_pg_f2_storage::manifest::fsm::entry::sift_fsm_shrink_block;
pub use sift_pg_f2_storage::manifest::fsm::entry::sift_fsm_slab_rehome_start;
pub use sift_pg_f2_storage::manifest::fsm::entry::sift_fsm_slab_room_below;
pub use sift_pg_f2_storage::manifest::fsm::entry::sift_fsm_tail_coarse;
pub use sift_pg_f2_storage::manifest::fsm::entry::sift_fsm_tail_shrink;
pub use sift_pg_f2_storage::manifest::fsm::entry::sift_uncommitted_guard_alloc_meta;
pub use sift_pg_f2_storage::manifest::fsm::entry::sift_uncommitted_guard_track_extents;
pub use sift_pg_f2_storage::manifest::fsm::entry::sift_uncommitted_guard_transfer;
pub use sift_pg_f2_storage::manifest::fsm::rehome_coalesce::sift_fsm_meta_move_set;
pub use sift_pg_f2_storage::manifest::fsm::release_guard::CSiftUncommittedGuard;
pub use sift_pg_f2_storage::manifest::fsm::release_guard::sift_fsm_release_part_quiet;
pub use sift_pg_f2_storage::manifest::fsm::release_guard::sift_rs_uncommitted_guard_track_part;
pub use sift_pg_f2_storage::manifest::fsm::release_guard::sift_uncommitted_guard_abort_quiet;
pub use sift_pg_f2_storage::manifest::fsm::release_guard::sift_uncommitted_guard_disarm;
pub use sift_pg_f2_storage::manifest::fsm::release_guard::sift_uncommitted_guard_finish;
pub use sift_pg_f2_storage::manifest::fsm::release_guard::sift_uncommitted_guard_init;
pub use sift_pg_f2_storage::manifest::fsm::rt::page_set_used;
pub use sift_pg_f2_storage::manifest::fsm::rt::sift_fsm_alloc_below;
pub use sift_pg_f2_storage::manifest::fsm::rt_reclaim::sift_fsm_reclaim_maintenance;
pub use sift_pg_f2_storage::manifest::fsm::rt_release::sift_fsm_meta_pool_drain;
pub use sift_pg_f2_storage::manifest::fsm::rt_release::sift_fsm_quarantine_backpressure_min;
pub use sift_pg_f2_storage::manifest::fsm::rt_release::sift_fsm_reclaim;
pub use sift_pg_f2_storage::manifest::fsm::rt_release::sift_fsm_reclaim_exclusive;
pub use sift_pg_f2_storage::manifest::fsm::rt_release::sift_fsm_rehome_cut;
pub use sift_pg_f2_storage::manifest::fsm::rt_release::sift_fsm_release;
pub use sift_pg_f2_storage::manifest::fsm::rt_sweep::sift_fsm_mark_clean_init;
pub use sift_pg_f2_storage::manifest::fsm::rt_sweep::sift_fsm_note_orphans;
pub use sift_pg_f2_storage::manifest::mf::rt_parts::sift_manifest_read_scopes;
pub use sift_pg_f2_storage::manifest::mf::rt_parts::sift_source_begin;
pub use sift_pg_f2_storage::manifest::mf::rt_parts::sift_source_close;
pub use sift_pg_f2_storage::manifest::mf::rt_parts::sift_source_next;
pub use sift_pg_f2_storage::manifest::mf::rt_read::sift_manifest_any_partition;
pub use sift_pg_f2_storage::manifest::mf::rt_read::sift_manifest_walk_partitions;
pub use sift_pg_f2_storage::manifest::mf::rt_tail::sift_part_tail_read;
pub use sift_pg_f2_storage::manifest::mf::rt_tail::sift_plan_ensure_hydrated;
pub use sift_pg_f2_storage::manifest::mf::rt_tail::sift_plan_ensure_inputs;
pub use sift_pg_f2_storage::manifest::mf::rt_tail::sift_plan_has_l0;
pub use sift_pg_f2_storage::manifest::mf::rt_tail::sift_plan_hydrated_get;
pub use sift_pg_f2_storage::manifest::mf::rt_write::sift_manifest_commit_directory;
pub use sift_pg_f2_storage::manifest::prog_vm_rt::sift_f2_progress_part_done;
pub use sift_pg_f2_storage::manifest::prog_vm_rt::sift_f2_progress_parts;
pub use sift_pg_f2_storage::manifest::prog_vm_rt::sift_f2_progress_phase;
pub use sift_pg_f2_storage::manifest::rt::bulk::sift_f2_chain_read;
pub use sift_pg_f2_storage::manifest::rt::bulk::sift_f2_chain_write;
pub use sift_pg_f2_storage::manifest::rt::inspect::sift_f2_inspect_free;
pub use sift_pg_f2_storage::manifest::rt::io_meta::sift_f2_track_metadata;
pub use sift_pg_f2_storage::manifest::rt::io_meta::sift_page_init_part;
pub use sift_pg_f2_storage::manifest::rt::io_meta::sift_xlog_done;
pub use sift_pg_f2_storage::manifest::sift_r3_current_mcxt;
pub use sift_pg_f2_storage::storage::abi::granule::maxalign64;
pub use sift_pg_f2_storage::storage::build::delta_hooks::sift_f2d_f24_ext_write_allowed;
pub use sift_pg_f2_storage::storage::build::metadata_hooks::sift_f2d_col_def_is_wide;
pub use sift_pg_f2_storage::storage::codec::blob::pad8;
pub use sift_pg_f2_storage::storage::col_delta::srv_scan::sift_cdi_read_tids;
pub use sift_pg_f2_storage::storage::common::host_alloc_bytes;
pub use sift_pg_f2_storage::storage::common::host_free_ptr;
pub use sift_pg_f2_storage::storage::common::part_buf_append;
pub use sift_pg_f2_storage::storage::common::part_buf_free;
pub use sift_pg_f2_storage::storage::common::part_buf_reserve;
pub use sift_pg_f2_storage::storage::common::read_u64_le;
pub use sift_pg_f2_storage::storage::compact::corr_row::sift_corr_row_diff_after_fold;
pub use sift_pg_f2_storage::storage::compact::corr_row::sift_corr_row_init;
pub use sift_pg_f2_storage::storage::compact::corr_row::sift_corr_row_snapshot_before_fold;
pub use sift_pg_f2_storage::storage::compact::hybrid::exec::sift_dicts_section;
pub use sift_pg_f2_storage::storage::compact::hybrid::splice::sift_derived_list_assemble;
pub use sift_pg_f2_storage::storage::compact::runner::hybrid::dict_api::sift_hybrid_encode_col_dcodes;
pub use sift_pg_f2_storage::storage::compact::runner::hybrid::point_api::fmix64;
pub use sift_pg_f2_storage::storage::compact::runner::par_api::maxalign;
pub use sift_pg_f2_storage::storage::compact::runner::pg_leaves::sift_mem_allocset_create as compact_sift_mem_allocset_create;
pub use sift_pg_f2_storage::storage::compact::runner::vac::req_plan_api::sift_f2_maint_request;
pub use sift_pg_f2_storage::storage::compact::runner::vac::req_plan_api::sift_f2_maint_request_tier;
pub use sift_pg_f2_storage::storage::compact::runner::xform_lineage_api::sift_compact_lineage_dict_map;
pub use sift_pg_f2_storage::storage::compact::runner::xform_lineage_api::sift_compact_lineage_read_desc;
pub use sift_pg_f2_storage::storage::compact::runner::xform_lineage_api::sift_compact_lineage_source_gens;
pub use sift_pg_f2_storage::storage::compact::runner::xform_lineage_api::sift_transform_collect_inline_inputs;
pub use sift_pg_f2_storage::storage::compact::runner::xform_lineage_api::sift_transform_draft_add_folds;
pub use sift_pg_f2_storage::storage::compact::runner::xform_lineage_api::sift_transform_draft_capture_generic;
pub use sift_pg_f2_storage::storage::compact::runner::xform_log_api::sift_transform_abort;
pub use sift_pg_f2_storage::storage::compact::runner::xform_log_api::sift_transform_max_seq_at_version;
pub use sift_pg_f2_storage::storage::compact::runner::xform_log_api::sift_transform_part_blocks;
pub use sift_pg_f2_storage::storage::compact::runner::xform_log_api::sift_transform_prepare_batch;
pub use sift_pg_f2_storage::storage::compact::runner::xform_log_api::sift_transform_prune;
pub use sift_pg_f2_storage::storage::compact::runner::xform_log_api::sift_transform_read_part_event;
pub use sift_pg_f2_storage::storage::compact::runner::xform_rcache_api::sift_transform_read_root;
pub use sift_pg_f2_storage::storage::compact::runner::xform_rcache_api::sift_transform_root_cache_repoint;
pub use sift_pg_f2_storage::storage::compact::runner::xform_rcache_api::sift_transform_root_free;
pub use sift_pg_f2_storage::storage::compact::xform::batch::sift_transform_draft_free;
pub use sift_pg_f2_storage::storage::compact::xform::batch::sift_transform_event_free;
pub use sift_pg_f2_storage::storage::compact::xform::resolve::sift_transform_has_folded;
pub use sift_pg_f2_storage::storage::compact::xform::resolve::sift_transform_preagg_corrs_free;
pub use sift_pg_f2_storage::storage::compact::xform::resolve::sift_transform_read_preagg_corrs;
pub use sift_pg_f2_storage::storage::compact::xform::resolve::sift_transform_to_scope_log;
pub use sift_pg_f2_storage::storage::cube::core::sift_dset_filter_cube_row;
pub use sift_pg_f2_storage::storage::cube::core::sift_dset_filter_pick;
pub use sift_pg_f2_storage::storage::cube::core::sift_scube_align_leaves;
pub use sift_pg_f2_storage::storage::cube::core::sift_sday_null_leaves;
pub use sift_pg_f2_storage::storage::cube::core::sift_sday_widen;
pub use sift_pg_f2_storage::storage::cube::fit::sift_scope_key_cube_mask;
pub use sift_pg_f2_storage::storage::cube::fit::sift_tstride_build;
pub use sift_pg_f2_storage::storage::cube::list::sift_rs_slc_builder_add;
pub use sift_pg_f2_storage::storage::cube::list::sift_rs_slc_builder_drop;
pub use sift_pg_f2_storage::storage::cube::list::sift_rs_slc_builder_finish;
pub use sift_pg_f2_storage::storage::cube::list::sift_rs_slc_builder_invalidate;
pub use sift_pg_f2_storage::storage::cube::list::sift_rs_slc_builder_new;
pub use sift_pg_f2_storage::storage::cube::list::sift_rs_slc_read_header;
pub use sift_pg_f2_storage::storage::cube::meas::sift_scope_base_bins_of;
pub use sift_pg_f2_storage::storage::cube::opt_v2::read_u16_le;
pub use sift_pg_f2_storage::storage::cube::scope::sift_scope_router_wants_part;
pub use sift_pg_f2_storage::storage::cube::scope::sift_scope_spans_valid;
pub use sift_pg_f2_storage::storage::derived::apply::sift_rs_derived_apply_carried_disp;
pub use sift_pg_f2_storage::storage::derived::core::sift_deps_pool_parse;
pub use sift_pg_f2_storage::storage::derived::core::sift_deps_pooled_refs_validate;
pub use sift_pg_f2_storage::storage::derived::core::sift_deps_ref_iter_init;
pub use sift_pg_f2_storage::storage::derived::core::sift_deps_ref_iter_next;
pub use sift_pg_f2_storage::storage::derived::split::sift_rs_derived_split_add_part;
pub use sift_pg_f2_storage::storage::derived::split::sift_rs_derived_split_dirty_part;
pub use sift_pg_f2_storage::storage::granule::codes::sift_granule_part_dict;
pub use sift_pg_f2_storage::storage::granule::part::read::sift_part_granule_fits;
pub use sift_pg_f2_storage::storage::granule::part::read::sift_part_granule_head_ok;
pub use sift_pg_f2_storage::storage::granule::vec::layout::sift_granule_dict_materialize_range;
pub use sift_pg_f2_storage::storage::granule::vec::layout::sift_r3_granule_dict_views;
pub use sift_pg_f2_storage::storage::l0::batch_codec::unzigzag;
pub use sift_pg_f2_storage::storage::l0::del::pend::stamp::sift_pdel_idx_build;
pub use sift_pg_f2_storage::storage::l0::del::pend::stamp::sift_pdel_idx_chain;
pub use sift_pg_f2_storage::storage::l0::del::sift_pend_del_stamp;
pub use sift_pg_f2_storage::storage::l0::delvec::api::sift_dv_dirty_granules;
pub use sift_pg_f2_storage::storage::l0::delvec::api::sift_dv_extents;
pub use sift_pg_f2_storage::storage::l0::delvec::api::sift_dv_mask64;
pub use sift_pg_f2_storage::storage::l0::delvec::api::sift_dv_read;
pub use sift_pg_f2_storage::storage::l0::delvec::api::sift_dv_read_stream;
pub use sift_pg_f2_storage::storage::l0::delvec::api::sift_dv_refresh_desc;
pub use sift_pg_f2_storage::storage::l0::delvec::api::sift_dv_stamp;
pub use sift_pg_f2_storage::storage::l0::delvec::api::sift_dv_stream_len;
pub use sift_pg_f2_storage::storage::l0::delvec::api::sift_dv_visible_rows;
pub use sift_pg_f2_storage::storage::l0::delvec::dv_exports::sift_dv_granule;
pub use sift_pg_f2_storage::storage::l0::delvec::dv_exports::sift_dv_granule_equal;
pub use sift_pg_f2_storage::storage::l0::delvec::fxid_precedes;
pub use sift_pg_f2_storage::storage::l0::delvec_wire::sift_dv_cov_check_stream;
pub use sift_pg_f2_storage::storage::l0::delvec_wire::sift_dvd_check_stream;
pub use sift_pg_f2_storage::storage::l0::ops::l0_api::sift_href_rows;
pub use sift_pg_f2_storage::storage::l0::ops::slab::sift_l0_slab_read;
pub use sift_pg_f2_storage::storage::l0::ops::slab::sift_l0_slab_stamp;
pub use sift_pg_f2_storage::storage::l0::ops::stage_exports::sift_stage_has_pending;
pub use sift_pg_f2_storage::storage::l0::rdep::sift_rdep_add_i64;
pub use sift_pg_f2_storage::storage::l0::rdep::sift_rdep_builder_finish;
pub use sift_pg_f2_storage::storage::l0::rdep::sift_rdep_builder_free;
pub use sift_pg_f2_storage::storage::l0::rdep::sift_rdep_builder_init;
pub use sift_pg_f2_storage::storage::l0::rdep_read::sift_rdep_lookup_hash;
pub use sift_pg_f2_storage::storage::l0::rdep_read::sift_rdep_lookup_i64;
pub use sift_pg_f2_storage::storage::l0::rdep_read::sift_rdep_mark_bm;
pub use sift_pg_f2_storage::storage::l0::rdep_read::sift_rdep_validate;
pub use sift_pg_f2_storage::storage::l0::rdep_read::sift_rdep_validate_header;
pub use sift_pg_f2_storage::storage::l0::rowbuf::api::sift_rowbuf_add_granule_cols;
pub use sift_pg_f2_storage::storage::l0::rowbuf::api::sift_rowbuf_new;
pub use sift_pg_f2_storage::storage::l0::rowbuf::buf_granule::sift_rowbuf_free;
pub use sift_pg_f2_storage::storage::l0::rowbuf::buf_granule::sift_rowbuf_rows;
pub use sift_pg_f2_storage::storage::l0::rowbuf::sift_r3_rb_granule_rows;
pub use sift_pg_f2_storage::storage::l0::uniq::sift_r3_uniq_cache_limit_bytes;
pub use sift_pg_f2_storage::storage::l0::zone_verdict::set_meets_i64;
pub use sift_pg_f2_storage::storage::l0::zone_verdict::sift_f2_zone_verdict;
pub use sift_pg_f2_storage::storage::leaf::call_a;
pub use sift_pg_f2_storage::storage::leaf::call_b;
pub use sift_pg_f2_storage::storage::leaf::call_c;
pub use sift_pg_f2_storage::storage::leaf::lc;
pub use sift_pg_f2_storage::storage::leaf::pg_list_len;
pub use sift_pg_f2_storage::storage::leaf::pg_list_nth;
pub use sift_pg_f2_storage::storage::leaf::pg_list_nth_int;
pub use sift_pg_f2_storage::storage::leaf::pg_mcxt_alloc;
pub use sift_pg_f2_storage::storage::leaf::pg_mcxt_current;
pub use sift_pg_f2_storage::storage::leaf::pg_mcxt_parent;
pub use sift_pg_f2_storage::storage::leaf::pg_mcxt_switch;
pub use sift_pg_f2_storage::storage::leaf::pg_pfree;
pub use sift_pg_f2_storage::storage::leaf::pg_repalloc0;
pub use sift_pg_f2_storage::storage::leaf::pg_slot_getattr;
pub use sift_pg_f2_storage::storage::leaf::qc;
pub use sift_pg_f2_storage::storage::lookup::build_read::finish::sift_derived_list_abort;
pub use sift_pg_f2_storage::storage::lookup::build_read::finish::sift_derived_list_add;
pub use sift_pg_f2_storage::storage::lookup::build_read::finish::sift_derived_list_finish;
pub use sift_pg_f2_storage::storage::lookup::build_read::finish::sift_derived_list_set_deps_out;
pub use sift_pg_f2_storage::storage::lookup::build_read::sift_derived_list_begin_on_view;
pub use sift_pg_f2_storage::storage::lookup::build_read::sift_derived_list_build_granule_current;
pub use sift_pg_f2_storage::storage::lookup::build_read::sift_derived_list_copy_granule_remap;
pub use sift_pg_f2_storage::storage::lookup::build_read::sift_derived_list_remap_granule;
pub use sift_pg_f2_storage::storage::lookup::build_read::sift_derived_list_skip_granule;
pub use sift_pg_f2_storage::storage::lookup::build_read::sift_derived_list_used;
pub use sift_pg_f2_storage::storage::lookup::build_read::sift_rs_lookup_bloom_union;
pub use sift_pg_f2_storage::storage::lookup::codecs::sift_lookup_raw_open;
pub use sift_pg_f2_storage::storage::lookup::codecs::sift_rs_lookup_raw_decode_api;
pub use sift_pg_f2_storage::storage::lookup::decl_cache::sift_rs_deps_base_zones_pruned;
pub use sift_pg_f2_storage::storage::lookup::decl_cache::sift_rs_dirty_view_insert;
pub use sift_pg_f2_storage::storage::lookup::decl_cache::sift_rs_dirty_view_probe;
pub use sift_pg_f2_storage::storage::lookup::decl_cache::sift_rs_entity_cache_erase;
pub use sift_pg_f2_storage::storage::lookup::decl_cache::sift_rs_entity_cache_find;
pub use sift_pg_f2_storage::storage::lookup::decl_cache::sift_rs_entity_cache_put;
pub use sift_pg_f2_storage::storage::lookup::decl_cache::sift_rs_entity_filter_missing_fks;
pub use sift_pg_f2_storage::storage::lookup::decl_cache::sift_rs_lookup_cache_free;
pub use sift_pg_f2_storage::storage::lookup::decl_cache::sift_rs_lookup_cache_new;
pub use sift_pg_f2_storage::storage::lookup::decl_cache::sift_rs_lookup_decl_parse;
pub use sift_pg_f2_storage::storage::lookup::decl_cache::sift_rs_lookup_is_bypass_suffix;
pub use sift_pg_f2_storage::storage::lookup::decl_cache::sift_rs_lookup_lru_evict;
pub use sift_pg_f2_storage::storage::lookup::decl_cache::sift_rs_lookup_lru_find;
pub use sift_pg_f2_storage::storage::lookup::decl_cache::sift_rs_lookup_lru_insert;
pub use sift_pg_f2_storage::storage::lookup::decl_cache::sift_rs_lookup_lru_stats;
pub use sift_pg_f2_storage::storage::lookup::decl_cache::sift_rs_lookup_match_leaf;
pub use sift_pg_f2_storage::storage::lookup::decl_cache::sift_rs_lookup_stage_name;
pub use sift_pg_f2_storage::storage::lookup::decl_cache::sift_rs_str_pool_find;
pub use sift_pg_f2_storage::storage::lookup::decl_cache::sift_rs_str_pool_insert;
pub use sift_pg_f2_storage::storage::lookup::deps_writer::sift_deps_writer_begin;
pub use sift_pg_f2_storage::storage::lookup::deps_writer::sift_deps_writer_close;
pub use sift_pg_f2_storage::storage::lookup::deps_writer::sift_deps_writer_copy_slot;
pub use sift_pg_f2_storage::storage::lookup::deps_writer::sift_deps_writer_finish;
pub use sift_pg_f2_storage::storage::lookup::deps_writer::sift_deps_writer_has_rdep;
pub use sift_pg_f2_storage::storage::lookup::dict::sift_rs_lookup_btree_last_key;
pub use sift_pg_f2_storage::storage::lookup::dict::sift_rs_lookup_btree_score;
pub use sift_pg_f2_storage::storage::lookup::dict::sift_rs_lookup_collect_prefetch_fks;
pub use sift_pg_f2_storage::storage::lookup::dict::sift_rs_lookup_hdr_attrs_mask;
pub use sift_pg_f2_storage::storage::lookup::impact::sift_derived_list_stamps_current;
pub use sift_pg_f2_storage::storage::lookup::impact::sift_lookup_impact_label;
pub use sift_pg_f2_storage::storage::lookup::impact::sift_lookup_plan_ctx_end;
pub use sift_pg_f2_storage::storage::lookup::impact::sift_lookup_plan_ctx_init;
pub use sift_pg_f2_storage::storage::lookup::impact::sift_lookup_plan_part;
pub use sift_pg_f2_storage::storage::lookup::raw_map::sift_derived_list_matches_plan;
pub use sift_pg_f2_storage::storage::lookup::raw_map::sift_rs_derived_list_validate_hdr;
pub use sift_pg_f2_storage::storage::lookup::route::lookup_route_finish;
pub use sift_pg_f2_storage::storage::meta::plan::sift_col_meta_read_tail;
pub use sift_pg_f2_storage::storage::meta::plan::sift_col_meta_tail_apply;
pub use sift_pg_f2_storage::storage::meta::plan::sift_col_meta_tail_check_hdr;
pub use sift_pg_f2_storage::storage::part::base::api::sift_part_blocks;
pub use sift_pg_f2_storage::storage::part::base::api::sift_part_in_memory;
pub use sift_pg_f2_storage::storage::part::base::api::sift_part_move_tail;
pub use sift_pg_f2_storage::storage::part::base::api::sift_part_move_tail_guarded;
pub use sift_pg_f2_storage::storage::part::base::api::sift_part_open_desc;
pub use sift_pg_f2_storage::storage::part::base::api::sift_part_read_section;
pub use sift_pg_f2_storage::storage::part::base::api::sift_part_read_section_bytes;
pub use sift_pg_f2_storage::storage::part::base::api::sift_part_read_section_prefix;
pub use sift_pg_f2_storage::storage::part::base::api::sift_part_section_length;
pub use sift_pg_f2_storage::storage::part::base::api::sift_part_view_section;
pub use sift_pg_f2_storage::storage::part::base::api::sift_part_write;
pub use sift_pg_f2_storage::storage::part::base::format_exports::sift_part_write_cost;
pub use sift_pg_f2_storage::storage::part::base::format_exports::sift_r3_part_write;
pub use sift_pg_f2_storage::storage::part::base::read::sift_part_section;
pub use sift_pg_f2_storage::storage::part::base::sift_part_open;
pub use sift_pg_f2_storage::storage::part::granule_state::cd_att_bit as granule_cd_att_bit;
pub use sift_pg_f2_storage::storage::part::granule_state::sift_granule_state_digest_col_patch;
pub use sift_pg_f2_storage::storage::part::granule_state::sift_granule_state_digest_finish;
pub use sift_pg_f2_storage::storage::part::granule_state::sift_granule_state_find;
pub use sift_pg_f2_storage::storage::part::granule_state::sift_granule_state_project_digest;
pub use sift_pg_f2_storage::storage::part::marks::sift_f2_key_plan;
pub use sift_pg_f2_storage::storage::part::prune::sift_f2_entry_overlaps;
pub use sift_pg_f2_storage::storage::part::prune::sift_f2_granule_spans;
pub use sift_pg_f2_storage::storage::part::prune::sift_f2_key_set;
pub use sift_pg_f2_storage::storage::part::prune::sift_f2_part_meets_time;
pub use sift_pg_f2_storage::storage::part::prune::sift_f2_part_overlaps;
pub use sift_pg_f2_storage::storage::part::vis::sift_vis_granule_inserts_settled;
pub use sift_pg_f2_storage::storage::part::vis::sift_vis_inserted_cached;
pub use sift_pg_f2_storage::storage::part::vis::sift_vis_part_inserts_settled;
pub use sift_pg_f2_storage::storage::part::vis::sift_vis_snap_xmin;
pub use sift_pg_f2_storage::storage::preagg::engine::sift_rs_preagg_gran_exceeds_budget;
pub use sift_pg_f2_storage::storage::preagg::rollup::sift_preagg_rollup_elidable;
pub use sift_pg_f2_storage::storage::preagg::rollup::sift_preagg_rollup_elide;
pub use sift_pg_f2_storage::storage::preagg::rollup::sift_preagg_sec_gran_cells;
pub use sift_pg_f2_storage::storage::preagg::types::read_spec_to_rust;
pub use sift_pg_f2_storage::storage::preagg::v2_add::sift_preagg_v2_cube_elems;
pub use sift_pg_f2_storage::storage::preagg::v2_add::sift_preagg_v2_member_rows;
pub use sift_pg_f2_storage::storage::preagg::v2_add::sift_rs_preagg_v2_add_selected;
pub use sift_pg_f2_storage::storage::preagg::v2_add::sift_rs_preagg_v2_grow;
pub use sift_pg_f2_storage::storage::preagg::v2_add::sift_rs_preagg_v2_remap_images;
pub use sift_pg_f2_storage::storage::preagg::v2_add::sift_rs_preagg_v2_skip_granule;
pub use sift_pg_f2_storage::storage::preagg::v2_join::sift_rs_preagg_v2_copy_granule;
pub use sift_pg_f2_storage::storage::preagg::v2_join::sift_rs_preagg_v2_join;
pub use sift_pg_f2_storage::storage::preagg::v2_read::entry::sift_rs_preagg_cube_skipped_grans;
pub use sift_pg_f2_storage::storage::preagg::v2_read::entry::sift_rs_preagg_dist_span_read;
pub use sift_pg_f2_storage::storage::preagg::v2_read::entry::sift_rs_preagg_gran_dist_batch_read;
pub use sift_pg_f2_storage::storage::preagg::v2_read::entry::sift_rs_preagg_gran_nulls_read;
pub use sift_pg_f2_storage::storage::preagg::v2_read::entry::sift_rs_preagg_gran_read;
pub use sift_pg_f2_storage::storage::preagg::v2_read::entry::sift_rs_preagg_gran_wire_len;
pub use sift_pg_f2_storage::storage::preagg::v2_stage::build_cube_bytes;
pub use sift_pg_f2_storage::storage::preagg::v2_stage::sift_preagg_build_fits;
pub use sift_pg_f2_storage::storage::preagg::v2_stage::sift_preagg_v2_stage_granules;
pub use sift_pg_f2_storage::storage::preagg::v2_stage::sift_rs_preagg_v2_finish_ng;
pub use sift_pg_f2_storage::storage::preagg::v2_wire::sift_rs_preagg_part_open_embedded;
pub use sift_pg_f2_storage::storage::preagg::v2_wire::wire_layout_buf;
pub use sift_pg_f2_storage::storage::root::cache::sift_plan_cache_get;
pub use sift_pg_f2_storage::storage::root::cache::sift_plan_cache_get_plan;
pub use sift_pg_f2_storage::storage::root::cache::views::sift_plan_scope_map_get;
pub use sift_pg_f2_storage::storage::root::cache::views::sift_plan_scope_map_put;
pub use sift_pg_f2_storage::storage::root::check::sift_f2_check_part;
pub use sift_pg_f2_storage::storage::root::dml::write::sift_f2_settled_manifest;
pub use sift_pg_f2_storage::storage::root::dml::write::sift_f2_try_settled_manifest;
pub use sift_pg_f2_storage::storage::root::entry::sift_f2_pending_dead_head;
pub use sift_pg_f2_storage::storage::root::entry::sift_f2_staged_index;
pub use sift_pg_f2_storage::storage::root::journal::ops::sift_f2_journal_flush;
pub use sift_pg_f2_storage::storage::root::rel::meta::sift_col_meta_upgrade_minor;
pub use sift_pg_f2_storage::storage::root::rel::meta_ops::sift_col_meta_note_ok;
pub use sift_pg_f2_storage::storage::root::rel::meta_ops::sift_col_meta_read;
pub use sift_pg_f2_storage::storage::root::rel::rel::sift_f2_def_map_key;
pub use sift_pg_f2_storage::storage::root::rel::rel::sift_f2_def_top_key;
pub use sift_pg_f2_storage::storage::root::stor::sift_derived_proj_spec;
pub use sift_pg_f2_storage::storage::root::stor::sift_proj_host_fill_col;
pub use sift_pg_f2_storage::storage::root::stor::sift_proj_host_store_ncols;
pub use sift_pg_f2_storage::storage::root::tail::rehome::sift_f2_reclaimable_blocks;
pub use sift_pg_f2_storage::storage::root::tail::sift_tail_write_below_cut;
pub use sift_pg_f2_storage::storage::root::trampolines::sift_granule_state_ensure_compat;
pub use sift_pg_f2_storage::storage::root::trampolines::sift_granule_state_read;
pub use sift_pg_f2_storage::storage::root::trampolines::sift_granule_state_serialize;
pub use sift_pg_f2_storage::storage::root::trampolines::sift_part_decoded_size;
pub use sift_pg_f2_storage::storage::root::trampolines::sift_skip_open;
pub use sift_pg_f2_storage::storage::root::trampolines::sift_skip_probe;
pub use sift_pg_f2_storage::storage::root::trampolines::sift_skip_query;
pub use sift_pg_f2_storage::storage::root::trampolines::sift_tid_hash_find;
pub use sift_pg_f2_storage::storage::root::view::sift_f2_decode_keyp;
pub use sift_pg_f2_storage::storage::root::view::sift_f2_decode_view;
pub use sift_pg_f2_storage::storage::root::view::sift_f2_rowbuf_view;
pub use sift_pg_f2_storage::storage::store::jsonb::sift_f2_path_granule_exact;
pub use sift_pg_f2_storage::storage::store::sift_f2_store_open;
#[cfg(feature = "testing")]
pub use sift_pg_f2_storage::storage::{
    cube::fit::sift_scope_key_dayrange_cube,
    test_sql::{
        common_capi::f2t_dir_rows,
        stats::{
            sift_f2_build_add_derived_temp, sift_f2_build_set_derived_parts,
            sift_f2_build_set_derived_workers, sift_f2_build_stats_reset,
        },
    },
};
use std::sync::OnceLock;

static HOST: OnceLock<&'static F2ScopeHost> = OnceLock::new();

/// Installs the table; later calls keep the first one.
pub fn register_host(table: &'static F2ScopeHost) {
    HOST.get_or_init(|| table);
}

#[inline]
fn host() -> &'static F2ScopeHost {
    match HOST.get() {
        Some(table) => table,
        None => {
            unreachable!("F2ScopeHost is registered at load, before any F2 scope entry point runs")
        }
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
pub use sift_pg_agg_exec::scan::gather::{sift_gather_width, sift_vec_gather, sift_vec_gather_nan};
pub use sift_pg_agg_exec::scan::vet::{sift_rs_agg_tid_mask, sift_rs_agg_vet_mask};
pub use sift_pg_agg_exec::two::fold::{
    sift_rs_two_fold_arm, sift_rs_two_fold_direct_attno as sift_two_fold_direct_attno,
    sift_rs_two_fold_direct_const as sift_two_fold_direct_const,
    sift_rs_two_fold_direct_spine as sift_two_fold_direct_spine,
    sift_rs_two_fold_direct_value as sift_two_fold_direct_value,
    sift_rs_two_fold_empty as sift_two_fold_empty, sift_rs_two_fold_eval_spine,
    sift_rs_two_fold_group as sift_two_fold_group, sift_rs_two_fold_merge_vecs,
    sift_rs_two_fold_partials as sift_two_fold_partials,
    sift_rs_two_fold_set_stream_parallel_batches as sift_two_fold_set_stream_parallel_batches,
    sift_rs_two_fold_values,
};
pub use sift_pg_agg_exec::two::hash::{
    sift_rs_two_hash_new, sift_rs_two_hash_next, sift_rs_two_hash_probe, sift_two_hash_close,
    sift_two_hash_collid, sift_two_hash_has_match, sift_two_hash_left, sift_two_hash_mark_matched,
    sift_two_hash_nkeys, sift_two_hash_nrows, sift_two_hash_null_safe, sift_two_hash_row_at,
    sift_two_hash_spilled, sift_two_hash_spine_typid, sift_two_hash_unique_keys,
    sift_two_hash_unmatched,
};
pub use sift_pg_agg_exec::unnest::cells::sift_agg_two_fact_probe;
pub use sift_pg_agg_exec::unnest::leaf::sift_agg_unnest_cardinality;
pub use sift_pg_agg_exec::unnest::path::sift_rs_un_path_recheck_rows;
pub use sift_pg_agg_exec::unnest::plan::{
    sift_agg_elem_int_bits, sift_agg_elem_read_type, sift_un_derive_clear,
    sift_un_emit_row_numbers, sift_un_fn_late,
};
pub use sift_pg_agg_exec::unnest::tail::sift_un_emit_derive_ins;
pub use sift_pg_agg_exec::vexpr::expr_str::sift_vx_strview;
pub use sift_pg_agg_exec::vexpr::host::sift_text_bytes_equal;
pub use sift_pg_agg_exec::{
    sift_host_alloc_huge, sift_host_current_mcxt, sift_host_realloc_huge, write_err_buf,
};
pub use sift_pg_agg_plan::plan::cte::leaf::{
    p_bms_add, p_bms_free, p_bms_members, p_list_free, p_list_len, p_list_nth, p_list_nth_int,
    p_list_nth_oid,
};
pub use sift_pg_agg_plan::plan::fuse::scope::sift_agg_fuse_detach;
pub use sift_pg_agg_plan::plan::group::genkeys::{
    sift_agg_genkeys_bytes, sift_agg_genkeys_datum, sift_agg_genkeys_is,
};
pub use sift_pg_agg_plan::plan::group::node::sift_agg_group_free;
pub use sift_pg_agg_plan::plan::group::root::sift_rs_mask_has_nan;
pub use sift_pg_agg_plan::plan::maint::entry::sift_index_quarantined;
pub use sift_pg_agg_plan::plan::maint::inspect::{
    sift_maint_history_note_step, sift_maint_rel_obs_note_run, sift_maint_rel_obs_note_synced,
    sift_maint_rel_obs_note_trigger, sift_maint_rel_obs_synced_ver,
};
pub use sift_pg_agg_plan::plan::maint::scheduler::sift_maint_workers_disabled;
pub use sift_pg_agg_plan::plan::node::datum::{
    native_datum_res, sift_agg_key_generic, sift_agg_native_datum, sift_agg_result_vec_type,
    sift_agg_type_native,
};
pub use sift_pg_agg_plan::plan::node::pipe::exports::{
    sift_agg_pipe_semi_reset, sift_agg_vec_col, sift_rs_pipe_finish, sift_rs_pipe_is_pure,
    sift_rs_pipe_run_pg, sift_rs_pipe_run_pure,
};
pub use sift_pg_agg_plan::plan::order::bsort::{
    sift_bsort_bytes_cmp, sift_bsort_end, sift_bsort_spilled, sift_bsort_spilled_bytes,
};
pub use sift_pg_agg_plan::plan::order::bsort_cursor::{
    sift_bsort_begin_raw, sift_bsort_finish, sift_bsort_next_raw, sift_bsort_put_raw,
};
pub use sift_pg_agg_plan::plan::quarantine::orch::{sift_index_known_out, sift_quarantine_planned};
pub use sift_pg_agg_plan::plan::s1::exports::sift_agg_pgexpr_vec_type;
pub use sift_pg_agg_plan::plan::scope::col_keys::sift_member_hash_bytes;
pub use sift_pg_agg_plan::plan::scope::keymap::{
    sift_keymap_bytes, sift_keymap_collect_begin, sift_keymap_collect_end, sift_keymap_hold,
    sift_keymap_open, sift_keymap_release,
};
pub use sift_pg_agg_plan::plan::scope::route_plan::{
    sift_agg_scope_router, sift_agg_scope_routers_equal,
};
pub use sift_pg_agg_plan::plan::scope::scan_shell::sift_keymap_transient_n;
pub use sift_pg_agg_plan::plan::scope::union_probe::{
    sift_agg_scope_union_probe_close, sift_agg_scope_union_probe_has_member,
    sift_agg_scope_union_probe_has_via_key, sift_agg_scope_union_probe_open,
};
pub use sift_pg_agg_plan::plan::star::dense::sift_star_dense_next;
pub use sift_pg_agg_plan::plan::star::host::key_filters::sift_agg_star_add_key_filters;
pub use sift_pg_agg_plan::plan::star::lazy::exec::{sift_star_lazy_same, sift_star_lazy_same_pay};
pub use sift_pg_agg_plan::plan::star::probe::{
    sift_star_apply, sift_star_gather_bits, sift_star_gather_str, sift_star_probe_key,
};
pub use sift_pg_agg_plan::plan::star::probe_batch::sift_rs_star_probe;
pub use sift_pg_agg_plan::plan::star::push::{sift_star_dim_range, sift_star_push};
pub use sift_pg_agg_plan::plan::star::run_exports::{
    sift_agg_star_close, sift_agg_star_joins_none, sift_agg_star_scan_end,
};
pub use sift_pg_agg_plan::plan::unnest::cursor::{sift_unnest_done, sift_unnest_expand};
pub use sift_pg_agg_plan::plan::unnest::elements::sift_agg_elem_null_cast_raises;
pub use sift_pg_agg_plan::plan::unnest::pairs::sift_un_late_row_gate;
pub use sift_pg_agg_plan::plan::unnest::pairs_emit::sift_un_pair_buf_free;
pub use sift_pg_agg_plan::plan::unnest::path_filter::sift_agg_unnest_path_bounds;
pub use sift_pg_agg_plan::plan::unnest::test_eval::{
    sift_agg_elem_eval_cols, sift_agg_elem_eval_pg,
};
pub use sift_pg_base::pg::externs::sift_host_pg_mcxt_delete;
pub use sift_pg_col::am::tramps_c::{sift_col_options_preagg, sift_ixscan_end};
pub use sift_pg_col::compress::{
    sift_colz_available, sift_colz_cctx_release, sift_colz_compress, sift_colz_decompress,
};
pub use sift_pg_col::gran::tramps_b::{
    sift_granule_array_layout, sift_granule_chunk_len, sift_granule_f8, sift_granule_ints,
    sift_granule_nonnull_rows, sift_granule_open_part, sift_granule_point_f8,
    sift_granule_point_ints, sift_granule_point_strs, sift_granule_str_codes, sift_granule_strs,
    sift_granule_strs_range, sift_granule_tags, sift_part_dict_load, sift_part_dicts_verify,
    sift_part_granule_dir, sift_part_read_granule, sift_part_read_granule_into,
    sift_part_read_nonnull_rows, sift_part_read_tstride,
};
pub use sift_pg_col::scope::tramps::{
    sift_scope_hop_journal, sift_scope_journal_index, sift_scope_pairs_multiset,
    sift_scope_time_leaf,
};
pub use sift_pg_col::shred::host_b::sift_shred_held_int;
pub use sift_pg_table::cd::api_io::{
    sift_col_delta_part_att_bloom, sift_col_delta_read_captured_chain,
};
pub use sift_pg_table::col::dict::{sift_cdict_create, sift_cdict_find};
pub use sift_pg_table::col_am::preds::{sift_col_preds_keep, sift_rs_col_key_preds};
pub use sift_pg_table::f2::api_cache::sift_tbl_f2_vis_begin;
pub use sift_pg_table::types::sift_host_mcxt_register_cb;

sift_pg_base::host_table! {
F2ScopeHost;
rs_unsafe fn desc_part_gen(desc: *const c_void) -> u64;
rs_unsafe fn mcxt_register_cb(cx: *mut HostMemCtx, cb: *mut PgMemCtxCallback, func: unsafe extern "C" fn(*mut c_void), arg: *mut c_void);
rs_unsafe fn sift_agg_pgexpr_item(s: *const CSiftAggSpec, d: *const CSiftAggDerive, out: *mut CSiftAggPgItem);
c_safe fn sift_agg_preagg_fn_map(fn_id: u32) -> bool;
c_safe fn sift_agg_preagg_fn_ok(fn_id: u32) -> bool;
c_unsafe fn sift_agg_preagg_month_start_date(month_id: i32, ok: *mut bool) -> i32;
c_unsafe fn sift_agg_preagg_star_vec_type(dim: *const sift_pg_agg_plan::plan::abi::star::CSiftStarDim, pay: c_int) -> u32;
c_unsafe fn sift_agg_preagg_visible_parts(heap: *mut HostRel, base: *mut c_void, snap: *mut HostSnap, plan_p: *mut *const CSiftPlanSnapshot, att_bloom: u64) -> CSiftPreaggVisibleParts;
c_unsafe fn sift_agg_vis_free(m: *mut c_void);
c_unsafe fn sift_agg_vis_open(m: *mut c_void, v: *mut c_void, index: *mut HostRel);
c_unsafe fn sift_agg_vis_part(m: *mut c_void, d: *const c_void);
c_unsafe fn sift_agg_vis_part_visible(m: *mut c_void, v: *const c_void, d: *const c_void) -> bool;
rs_unsafe fn sift_cache_cx_bytes(cx: *mut HostMemCtx) -> usize;
c_unsafe fn sift_cache_register(kind: *const CCacheKind);
c_unsafe fn sift_cache_room(need: usize) -> bool;
c_safe fn sift_cache_tick() -> u64;
c_unsafe fn sift_col_int_datum(typid: u32, d: usize, out: *mut i64) -> bool;
c_unsafe fn sift_conn_has(k: *const SiftConnKeysC, key: i64) -> bool;
c_unsafe fn sift_conn_keys_free(k: *mut SiftConnKeysC);
c_safe fn sift_conn_why_name(why: c_int) -> *const c_char;
c_unsafe fn sift_damage_caught(e: *const sift_abi::PgErrorData) -> bool;
c_unsafe fn sift_errctx_pop(ctx: *mut sift_pg_base::abi::engine::CErrCtx);
c_unsafe fn sift_errctx_push(ctx: *mut sift_pg_base::abi::engine::CErrCtx, relid: u32);
c_unsafe fn sift_f2_agg_dict_resolve_cached(cache_dict: *mut *const sift_pg_base::abi::sift_types::SiftGranuleDict, cache_gen: *mut u64, cache_code: *mut u32, dict: *const sift_pg_base::abi::sift_types::SiftGranuleDict, gen_id: u64, name: *const c_char, len: u32) -> u32;
c_safe fn sift_f2_pace_pay();
c_unsafe fn sift_f2_pull_stats(p: *const c_void) -> *const c_void;
c_safe fn sift_f2_step_budget() -> u64;
c_unsafe fn sift_f2_store_attr_leaves(s: *const c_void, att: c_int) -> c_int;
rs_unsafe fn sift_f2rs_unnest_dict_map_needs(ncols: i32, eused0: bool, force_all_fact: bool, has_rslot_elem_use: bool, nan_refused: *const bool, direct_slots: *const i32, ndirect: i32, non_dict_dim_fslots: *const i32, nfslots: i32, on_dim_rslots: *const i32, non_rslots: i32, all_rslots: *const i32, nall_rslots: i32, fact_need_out: *mut bool) -> bool;
rs_unsafe fn sift_f2rs_unnest_dict_pair_finish(mmatch: *const u32, nuniq: u32, unique_keys: bool, dim_next: *const u32, dim_nrows: u32, uniq_slot: *const u32, miss_row: *const u16, miss_uid: *const u16, nmiss: u32, pair_ht: *mut CUnDictPairSlot, match_out: *mut u32, m: u32) -> bool;
rs_unsafe fn sift_f2rs_unnest_dict_pair_lookup(pidx: *const u32, codes_out: *const u32, m: u32, dict_n: u32, has_kexpr: bool, kexpr_valid: *const u64, attr_type: u32, attr_all_valid: bool, attr_valid: *const u64, attr_data: *const c_void, attr_len: u32, pair_ht: *mut CUnDictPairSlot, pair_used: *mut u32, match_out: *mut u32, uniq_attr: *mut i64, uniq_code: *mut u32, uniq_slot: *mut u32, miss_row: *mut u16, miss_uid: *mut u16, nuniq_out: *mut u32, nmiss_out: *mut u32) -> bool;
rs_unsafe fn sift_f2rs_unnest_dict_use_budget(dict_n: u32, strview_sz: u64, vec_pad: u64, pair_slot_sz: u64, drv_widths: *const u64, ndrv: i32, dim_kexpr_widths: *const u64, dim_1key_flags: *const bool, ndims: i32) -> u64;
rs_unsafe fn sift_f2rs_unnest_gather_1key(dim_row: *const u32, dim_multi: *const u8, dict_cap: u32, codes_out: *const u32, m: u32, match_out: *mut u32) -> bool;
rs_unsafe fn sift_f2rs_unnest_gather_u32(src: *const u32, src_len: u32, pidx: *const u32, m: u32, dst: *mut u32);
c_unsafe fn sift_horizon_read_guard(index: *mut HostRel) -> bool;
c_unsafe fn sift_horizon_read_unguard(index: *mut HostRel, guarded: bool);
c_unsafe fn sift_horizon_vacuum_read_end(index: *mut HostRel);
rs_unsafe fn sift_horizon_vacuum_reading(index: *mut HostRel) -> bool;
c_safe fn sift_maint_aux_workers(change: c_int);
c_unsafe fn sift_maint_clear_job_err(m: *mut HostMaintTable, db: u32, rel: u32, kind: u32);
c_safe fn sift_maint_here_available() -> bool;
rs_unsafe fn sift_maint_note_derived_building(m: *mut HostMaintTable, db: u32, rel: u32, is_scope: bool);
rs_safe fn sift_maint_objects(bytes: u64);
rs_unsafe fn sift_maint_page_write_cost(rel: *mut HostRel, pages: u64) -> u64;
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
c_safe fn sift_maint_table() -> *mut HostMaintTable;
c_unsafe fn sift_maint_worker_options(rel: *mut HostRel) -> bool;
c_unsafe fn sift_mem_allocset_create(parent: *mut HostMemCtx, name: *const c_char) -> *mut c_void;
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
c_unsafe fn sift_par_barrier_init(b: *mut c_void);
c_unsafe fn sift_par_barrier_join(m: *mut sift_pg_base::abi::engine::CParMember, b: *mut c_void, pcxt: *mut c_void);
c_unsafe fn sift_par_barrier_lead(m: *mut sift_pg_base::abi::engine::CParMember, ev: u32);
c_unsafe fn sift_par_barrier_leave(m: *mut sift_pg_base::abi::engine::CParMember);
c_unsafe fn sift_par_end(ldr: *mut HostParallelLeader);
c_safe fn sift_par_pool_drain();
c_unsafe fn sift_par_pool_start(nthreads: c_int, fn_ptr: SiftParJobFn, stop_ptr: SiftParStopFn, ctx: *mut c_void);
c_safe fn sift_par_pool_threads() -> c_int;
c_unsafe fn sift_par_wait(ldr: *mut HostParallelLeader);
c_unsafe fn sift_par_worker_begin(w: *mut c_void, toc: *mut c_void);
c_unsafe fn sift_par_worker_end(w: *mut c_void);
rs_unsafe fn sift_pin_cache_bytes(ctx: *mut c_void) -> usize;
rs_unsafe fn sift_pin_cache_claim(c: *mut SiftPinCache) -> *mut SiftCacheSlot;
rs_unsafe fn sift_pin_cache_drop(c: *mut SiftPinCache, s: *mut SiftCacheSlot);
rs_unsafe fn sift_pin_cache_drop_all(ctx: *mut c_void);
rs_unsafe fn sift_pin_cache_drop_if(c: *mut SiftPinCache, hit: unsafe extern "C" fn(*const SiftCacheSlot, *const c_void) -> bool, arg: *const c_void);
c_unsafe fn sift_pin_cache_evict_one(ctx: *mut c_void) -> bool;
rs_unsafe fn sift_pin_cache_fill(c: *mut SiftPinCache, s: *mut SiftCacheSlot, cx: *mut HostMemCtx);
c_unsafe fn sift_pin_cache_oldest(ctx: *mut c_void) -> u64;
rs_unsafe fn sift_pin_cache_pin(c: *mut SiftPinCache, s: *mut SiftCacheSlot, reader: *mut HostMemCtx) -> *mut SiftCachePin;
c_unsafe fn sift_pin_cache_replace(c: *mut SiftPinCache, same: unsafe extern "C" fn(*const SiftCacheSlot, *const c_void) -> bool, key: *const c_void) -> *mut SiftCacheSlot;
c_unsafe fn sift_pin_cache_touch(c: *mut SiftPinCache, s: *mut SiftCacheSlot);
rs_unsafe fn sift_pin_cache_unpin(pin: *mut SiftCachePin);
c_unsafe fn sift_pin_cache_victim(c: *mut SiftPinCache) -> *mut SiftCacheSlot;
c_unsafe fn sift_preagg_stored_candidates(heap: *mut HostRel, preferred: u32, veto: *const c_void) -> *mut c_void;
c_unsafe fn sift_preagg_stored_close(stored: *mut CSiftPreaggStored);
c_unsafe fn sift_preagg_stored_ensure_ledger(stored: *mut CSiftPreaggStored) -> bool;
c_unsafe fn sift_preagg_stored_open(stored: *mut CSiftPreaggStored, heap: *mut HostRel, base: *mut c_void, indexoid: u32, fact_quals: *const c_void, group_leaf: c_int) -> bool;
c_unsafe fn sift_preagg_stored_part(stored: *mut CSiftPreaggStored, desc: *const SiftPartDesc) -> *const crate::f2::preagg::derived::abi::SiftDerivedRecord;
c_unsafe fn sift_progress_begin(index: *mut HostRel, job: i32) -> bool;
c_unsafe fn sift_progress_build(rel: *mut HostRel, index: *mut HostRel, phase: *const c_char);
c_safe fn sift_progress_build_count(done: u64, total: u64);
c_safe fn sift_progress_build_end();
c_safe fn sift_progress_build_inputs(published: u64, remaining: u64);
c_safe fn sift_progress_build_mem(mem_bytes: u64, mem_budget: u64, spills: u64);
c_unsafe fn sift_progress_build_phase(phase: *const c_char, total: u64);
rs_unsafe fn sift_progress_build_refresh(t: *const crate::f2::preagg::derived_plan_api::CRefreshTelemetry);
rs_safe fn sift_progress_build_reused(copied: u64, carried: u64);
c_safe fn sift_progress_build_rows(rows: u32);
c_safe fn sift_progress_build_unit();
rs_safe fn sift_progress_checkpoint();
c_safe fn sift_progress_end_more(began: bool, more: bool);
rs_safe fn sift_progress_in_build() -> bool;
rs_unsafe fn sift_progress_subphase(subphase: *const c_char);
rs_safe fn sift_qset_count() -> i32;
rs_safe fn sift_qset_generation() -> u64;
rs_unsafe fn sift_qset_has(loc: *const sift_shm::RelFileLocator) -> bool;
rs_unsafe fn sift_qset_remove(loc: *const sift_shm::RelFileLocator);
c_unsafe fn sift_r3_pg_list_append_in(cx: *mut HostMemCtx, list: *mut PgList, elem: *mut c_void, err: *mut SiftErrBuf) -> *mut PgList;
c_unsafe fn sift_r3_pg_list_len(list: *const PgList) -> c_int;
c_unsafe fn sift_r3_pg_list_nth(list: *const PgList, i: c_int) -> *mut c_void;
c_unsafe fn sift_r3_rs_f2_store_bind_quals(rel: *mut HostRel, store: *const sift_pg_table::types::CSiftF2Store, q: *mut CSiftStoreQuals, econtext: *mut sift_abi::PgExprContext, err: *mut SiftErrBuf) -> SiftStatus;
c_unsafe fn sift_r3_rs_f2_store_compile_quals(rel: *mut HostRel, store: *const sift_pg_table::types::CSiftF2Store, quals: *const c_void, jsonqual: *mut c_void, cx: *mut HostMemCtx, out: *mut CSiftStoreQuals, err: *mut SiftErrBuf) -> SiftStatus;
c_unsafe fn sift_r3_rs_pull_begin(rel: *mut HostRel, snap: *mut HostSnap, spec: *const CSiftF2PullSpec, out: *mut *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
c_unsafe fn sift_r3_rs_pull_begin_units(index: *mut HostRel, snap: *mut HostSnap, spec: *const CSiftF2PullSpec, staged: *const c_void, out: *mut *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
c_unsafe fn sift_r3_rs_pull_end(p: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
rs_unsafe fn sift_r3_rs_pull_next(p: *mut c_void, out: *mut *const CSiftF2ExtBatch, err: *mut SiftErrBuf) -> SiftStatus;
rs_unsafe fn sift_r3_rs_pull_payload(p: *mut c_void, i: c_int, row: u16, len: *mut u32, out: *mut *const c_char, err: *mut SiftErrBuf) -> SiftStatus;
c_unsafe fn sift_r3_rs_pull_unit(p: *mut c_void, ref_p: *const c_void, first: u32, n: u32, err: *mut SiftErrBuf) -> SiftStatus;
rs_unsafe fn sift_rs_map_preagg_begin(u: *mut CMapUnRun, out: *mut *mut CMapPreagg, err: *mut SiftErrBuf) -> SiftStatus;
rs_unsafe fn sift_rs_map_preagg_cover(m: *mut CMapPreagg, snap: *mut HostSnap, skip: *mut *const u64, nskip: *mut c_int, ret_out: *mut *const c_void, err: *mut SiftErrBuf) -> SiftStatus;
rs_unsafe fn sift_rs_map_preagg_end(m: *mut CMapPreagg, err: *mut SiftErrBuf) -> SiftStatus;
c_unsafe fn sift_rs_map_preagg_try_granule(m: *mut CMapPreagg, o: *const CSiftF2GranOffer, out: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
c_unsafe fn sift_rs_par_run(cfg: *const CParCfg, ops: *const CParOps, ctx: *mut c_void, arenas: *mut CParArenas, out_ok: *mut bool, out_rethrow_worker: *mut bool, out_worker_err: *mut sift_pg_core::sys::runtime::shm_par::CShmErr, err: *mut SiftErrBuf) -> SiftStatus;
c_unsafe fn sift_rs_r3_cache_adopt_in(cx: *mut HostMemCtx, parent_in: *mut HostMemCtx, err: *mut SiftErrBuf) -> SiftStatus;
c_unsafe fn sift_rs_r3_cache_commit(out_ok: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
c_unsafe fn sift_rs_r3_cache_room(need: usize, out_ok: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
c_unsafe fn sift_rs_r3_mem_init(t: *mut sift_pg_base::abi::engine::CMemTracker, name: *const c_char, parent_cx: *mut HostMemCtx, create_child: bool, cls: i32, nparticipants: i32, noperators: i32, err: *mut SiftErrBuf) -> SiftStatus;
c_unsafe fn sift_snap_vis_bytes(snap: *const HostSnap) -> usize;
c_unsafe fn sift_snap_vis_copy(snap: *const HostSnap, xids: *mut u32) -> sift_pg_base::abi::engine::SiftSnapVisKey;
c_unsafe fn sift_snap_vis_equal(k: *const sift_pg_base::abi::engine::SiftSnapVisKey, snap: *const HostSnap) -> bool;
c_safe fn sift_vacuum_maint_snap(latest: bool) -> *mut HostSnap;
c_safe fn sift_vacuum_rewrite_cap() -> u64;
rs_safe fn sift_vacuum_snapshot_blocked() -> bool;
c_safe fn sift_worker_paced() -> bool;
c_unsafe fn sift_xid_cache_init(c: *mut CXidCache, snap: *mut HostSnap);
c_unsafe fn sift_xid_horizon_init(c: *mut CXidHorizonCache, horizon: sift_pg_core::sys::common::CFullTransactionId);
c_unsafe fn sift_xid_horizon_status(c: *mut CXidHorizonCache, xid: u32) -> i32;
rs_unsafe fn vqual_compile_inner(spec: *const CSiftAggSpec, o: *const CSiftF2GranOffer, err: *mut SiftErrBuf) -> *mut CSiftPreaggVqual;
}
