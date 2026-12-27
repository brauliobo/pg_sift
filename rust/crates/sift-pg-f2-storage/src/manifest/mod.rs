pub mod aux;
pub mod batch;
pub mod col_delta;
pub mod col_delta_batch;
pub mod col_delta_coalesce;
pub mod col_delta_diff;
pub mod col_delta_idx;
pub mod col_delta_overlay;
pub mod col_delta_types;
pub mod col_vac_sparse;
pub mod common;
pub mod core;
pub mod core_ext_vis;
pub mod core_f2;
pub mod core_f2_dsm_rt;
pub mod core_f2_wrap;
pub mod core_f2_wrap_f2i;
pub mod core_f2_wrap_f2r;
pub mod core_f2_wrap_mf;
pub mod core_io;
pub mod core_walk_meta;
pub mod fm;
pub mod fm_entry;
pub mod fsm;
pub mod fsm_quarantine;
pub mod journal_pack;
pub mod mf;
pub mod ops;
pub mod owners_batch;
pub mod pg_io;
pub mod prog_vm_rt;
pub mod rt;
pub mod slab_reclaim_api;
pub mod tail_xlog;
pub mod tierdir;
pub mod vm_xlog_rt;
pub mod wide_cache_rt;
pub use common::*;
pub mod legacy_fsm {
    pub use super::common::{CSiftExtent, CSiftFsmSlabTableHdr, CSiftTailCoarse};
    pub use super::{
        aux as manifest_aux, col_delta_batch as col_delta_batch_ffi, core as manifest_core,
        fsm::core as fsm_core, fsm::rt_sweep as fsm_rt_sweep, journal_pack as journal_pack_ffi,
        mf::rt_read as mf_rt_read,
    };
}
pub mod legacy_r3 {
    pub use super::fm;
}
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_storage_manifest: sift_pg_base::FnTable<108> = sift_pg_base::FnTable([
    batch::sift_manifest_batch_expect as *const ::core::ffi::c_void,
    batch::sift_manifest_batch_retire as *const ::core::ffi::c_void,
    col_vac_sparse::sift_vac_sparse_collect as *const ::core::ffi::c_void,
    col_vac_sparse::sift_vac_sparse_probe_hash as *const ::core::ffi::c_void,
    col_vac_sparse::sift_vac_sparse_remaps as *const ::core::ffi::c_void,
    fm_entry::sift_cdi_patch_granule as *const ::core::ffi::c_void,
    fm_entry::sift_cdi_remap_tids as *const ::core::ffi::c_void,
    fm_entry::sift_cdi_walk_group as *const ::core::ffi::c_void,
    fm_entry::sift_col_delta_build_gran_map_at_cut as *const ::core::ffi::c_void,
    fm_entry::sift_col_delta_build_part_map as *const ::core::ffi::c_void,
    fm_entry::sift_vis_f2_current as *const ::core::ffi::c_void,
    fm_entry::sift_vis_f2_desc as *const ::core::ffi::c_void,
    fm_entry::sift_vis_f2_manifest_now as *const ::core::ffi::c_void,
    fm_entry::sift_vis_f2_part as *const ::core::ffi::c_void,
    fsm::core::sift_fsm_tail_coarse_eligible as *const ::core::ffi::c_void,
    fsm::core::sift_fsm_tail_enough as *const ::core::ffi::c_void,
    fsm::entry::sift_fsm_quarantine_peek as *const ::core::ffi::c_void,
    fsm::entry::sift_fsm_reclaim_blocker as *const ::core::ffi::c_void,
    fsm::entry::sift_fsm_shrink_block as *const ::core::ffi::c_void,
    fsm::entry::sift_fsm_suffix_blocks as *const ::core::ffi::c_void,
    fsm::entry::sift_fsm_tail_blocker as *const ::core::ffi::c_void,
    fsm::entry::sift_fsm_tail_blocks_fast as *const ::core::ffi::c_void,
    fsm::entry::sift_fsm_tail_coarse as *const ::core::ffi::c_void,
    fsm::entry::sift_fsm_tail_pending_meta_blocks as *const ::core::ffi::c_void,
    fsm::entry::sift_uncommitted_guard_alloc_meta as *const ::core::ffi::c_void,
    fsm::entry::sift_uncommitted_guard_track_blocks as *const ::core::ffi::c_void,
    fsm::entry::sift_uncommitted_guard_track_extents as *const ::core::ffi::c_void,
    fsm::release_guard::sift_fsm_release_blocks_quiet as *const ::core::ffi::c_void,
    fsm::release_guard::sift_uncommitted_guard_abort_quiet as *const ::core::ffi::c_void,
    fsm::release_guard::sift_uncommitted_guard_disarm as *const ::core::ffi::c_void,
    fsm::release_guard::sift_uncommitted_guard_finish as *const ::core::ffi::c_void,
    fsm::release_guard::sift_uncommitted_guard_init as *const ::core::ffi::c_void,
    fsm::rt_reclaim::sift_fsm_ctx_horizon as *const ::core::ffi::c_void,
    fsm::rt_reclaim::sift_fsm_reclaim_batch as *const ::core::ffi::c_void,
    fsm::rt_release::sift_fsm_check as *const ::core::ffi::c_void,
    fsm::rt_release::sift_fsm_meta_pool_drain as *const ::core::ffi::c_void,
    fsm::rt_release::sift_fsm_reclaim as *const ::core::ffi::c_void,
    fsm::rt_release::sift_fsm_release_unpublished as *const ::core::ffi::c_void,
    fsm::rt_release::sift_fsm_release_unpublished_blocks as *const ::core::ffi::c_void,
    fsm::rt_release::sift_fsm_release_unpublished_blocks_quiet as *const ::core::ffi::c_void,
    fsm::rt_sweep::sift_fsm_mark_clean_init as *const ::core::ffi::c_void,
    fsm::rt_sweep::sift_fsm_note_orphans as *const ::core::ffi::c_void,
    fsm::rt_sweep::sift_fsm_sweep_orphans as *const ::core::ffi::c_void,
    mf::rt_parts::sift_manifest_check as *const ::core::ffi::c_void,
    mf::rt_parts::sift_manifest_read_col_delta as *const ::core::ffi::c_void,
    mf::rt_parts::sift_manifest_read_scopes as *const ::core::ffi::c_void,
    mf::rt_parts::sift_source_begin as *const ::core::ffi::c_void,
    mf::rt_parts::sift_source_close as *const ::core::ffi::c_void,
    mf::rt_parts::sift_source_next as *const ::core::ffi::c_void,
    mf::rt_edit::sift_manifest_merge as *const ::core::ffi::c_void,
    mf::rt_edit::sift_manifest_split as *const ::core::ffi::c_void,
    mf::rt_owners::sift_manifest_batch_begin as *const ::core::ffi::c_void,
    mf::rt_owners::sift_manifest_batch_end as *const ::core::ffi::c_void,
    mf::rt_owners::sift_manifest_batch_publish as *const ::core::ffi::c_void,
    mf::rt_owners::sift_manifest_batch_put as *const ::core::ffi::c_void,
    mf::rt_owners::sift_manifest_rehome_owners as *const ::core::ffi::c_void,
    mf::rt_read::sift_manifest_any_partition as *const ::core::ffi::c_void,
    mf::rt_read::sift_manifest_find_entry_ver as *const ::core::ffi::c_void,
    mf::rt_read::sift_manifest_find_key as *const ::core::ffi::c_void,
    mf::rt_read::sift_manifest_lock_pair as *const ::core::ffi::c_void,
    mf::rt_read::sift_manifest_lock_part as *const ::core::ffi::c_void,
    mf::rt_read::sift_manifest_route as *const ::core::ffi::c_void,
    mf::rt_read::sift_manifest_route_check as *const ::core::ffi::c_void,
    mf::rt_read::sift_manifest_walk_close as *const ::core::ffi::c_void,
    mf::rt_read::sift_manifest_walk_open as *const ::core::ffi::c_void,
    mf::rt_read::sift_manifest_walk_partitions as *const ::core::ffi::c_void,
    mf::rt_read::sift_mf_recheck_version as *const ::core::ffi::c_void,
    mf::rt_tail::sift_part_tail_read as *const ::core::ffi::c_void,
    mf::rt_tail::sift_part_tail_read_ver as *const ::core::ffi::c_void,
    mf::rt_tail::sift_part_tail_widen_l0_bounds as *const ::core::ffi::c_void,
    mf::rt_tail::sift_plan_ensure_hydrated as *const ::core::ffi::c_void,
    mf::rt_tail::sift_plan_has_l0 as *const ::core::ffi::c_void,
    mf::rt_tail::sift_plan_hydrate_tails as *const ::core::ffi::c_void,
    mf::rt_tail::sift_plan_hydrated_get as *const ::core::ffi::c_void,
    mf::rt_tail::sift_plan_hydrated_get_matching as *const ::core::ffi::c_void,
    mf::rt_tail::sift_plan_tail_stats as *const ::core::ffi::c_void,
    prog_vm_rt::sift_f2_choices as *const ::core::ffi::c_void,
    prog_vm_rt::sift_f2_progress_heap as *const ::core::ffi::c_void,
    prog_vm_rt::sift_f2_progress_parts as *const ::core::ffi::c_void,
    prog_vm_rt::sift_f2_progress_phase as *const ::core::ffi::c_void,
    prog_vm_rt::sift_f2_progress_scopes as *const ::core::ffi::c_void,
    prog_vm_rt::sift_f2_progress_scopes_done as *const ::core::ffi::c_void,
    prog_vm_rt::sift_f2_say_build as *const ::core::ffi::c_void,
    prog_vm_rt::sift_f2_say_maintain as *const ::core::ffi::c_void,
    prog_vm_rt::sift_f2_say_table_vacuum as *const ::core::ffi::c_void,
    prog_vm_rt::sift_f2_table_trace_begin as *const ::core::ffi::c_void,
    prog_vm_rt::sift_f2_trace_begin as *const ::core::ffi::c_void,
    prog_vm_rt::sift_f2_trace_end as *const ::core::ffi::c_void,
    prog_vm_rt::sift_f2_trace_phase as *const ::core::ffi::c_void,
    prog_vm_rt::sift_f2_trace_step as *const ::core::ffi::c_void,
    prog_vm_rt::sift_f2_vacuum_progress_total as *const ::core::ffi::c_void,
    rt::bulk::sift_bulk_abort as *const ::core::ffi::c_void,
    rt::bulk::sift_bulk_run_begin as *const ::core::ffi::c_void,
    rt::bulk::sift_bulk_run_eligible as *const ::core::ffi::c_void,
    rt::bulk::sift_bulk_run_file_private as *const ::core::ffi::c_void,
    rt::bulk::sift_bulk_run_fresh as *const ::core::ffi::c_void,
    rt::bulk::sift_bulk_run_set_building as *const ::core::ffi::c_void,
    rt::bulk::sift_bulk_run_start_fresh as *const ::core::ffi::c_void,
    rt::bulk::sift_f2_pages_write as *const ::core::ffi::c_void,
    rt::bulk::sift_fsm_try_bulk_extent as *const ::core::ffi::c_void,
    rt::io_meta::sift_blk_cover as *const ::core::ffi::c_void,
    rt::io_meta::sift_blk_covered as *const ::core::ffi::c_void,
    rt::io_meta::sift_blk_extend_logged as *const ::core::ffi::c_void,
    rt::io_meta::sift_ios_exec_slices as *const ::core::ffi::c_void,
    vm_xlog_rt::sift_mf_xlog_init_page as *const ::core::ffi::c_void,
    vm_xlog_rt::sift_vm_apply_clear as *const ::core::ffi::c_void,
    vm_xlog_rt::sift_vm_apply_clear_words as *const ::core::ffi::c_void,
    vm_xlog_rt::sift_vm_apply_set as *const ::core::ffi::c_void,
]);
