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
    batch::sift_manifest_batch_expect as *const (),
    batch::sift_manifest_batch_retire as *const (),
    col_vac_sparse::sift_vac_sparse_collect as *const (),
    col_vac_sparse::sift_vac_sparse_probe_hash as *const (),
    col_vac_sparse::sift_vac_sparse_remaps as *const (),
    fm_entry::sift_cdi_patch_granule as *const (),
    fm_entry::sift_cdi_remap_tids as *const (),
    fm_entry::sift_cdi_walk_group as *const (),
    fm_entry::sift_col_delta_build_gran_map_at_cut as *const (),
    fm_entry::sift_col_delta_build_part_map as *const (),
    fm_entry::sift_vis_f2_current as *const (),
    fm_entry::sift_vis_f2_desc as *const (),
    fm_entry::sift_vis_f2_manifest_now as *const (),
    fm_entry::sift_vis_f2_part as *const (),
    fsm::core::sift_fsm_tail_coarse_eligible as *const (),
    fsm::core::sift_fsm_tail_enough as *const (),
    fsm::entry::sift_fsm_quarantine_peek as *const (),
    fsm::entry::sift_fsm_reclaim_blocker as *const (),
    fsm::entry::sift_fsm_shrink_block as *const (),
    fsm::entry::sift_fsm_suffix_blocks as *const (),
    fsm::entry::sift_fsm_tail_blocker as *const (),
    fsm::entry::sift_fsm_tail_blocks_fast as *const (),
    fsm::entry::sift_fsm_tail_coarse as *const (),
    fsm::entry::sift_fsm_tail_pending_meta_blocks as *const (),
    fsm::entry::sift_uncommitted_guard_alloc_meta as *const (),
    fsm::entry::sift_uncommitted_guard_track_blocks as *const (),
    fsm::entry::sift_uncommitted_guard_track_extents as *const (),
    fsm::release_guard::sift_fsm_release_blocks_quiet as *const (),
    fsm::release_guard::sift_uncommitted_guard_abort_quiet as *const (),
    fsm::release_guard::sift_uncommitted_guard_disarm as *const (),
    fsm::release_guard::sift_uncommitted_guard_finish as *const (),
    fsm::release_guard::sift_uncommitted_guard_init as *const (),
    fsm::rt_reclaim::sift_fsm_ctx_horizon as *const (),
    fsm::rt_reclaim::sift_fsm_reclaim_batch as *const (),
    fsm::rt_release::sift_fsm_check as *const (),
    fsm::rt_release::sift_fsm_meta_pool_drain as *const (),
    fsm::rt_release::sift_fsm_reclaim as *const (),
    fsm::rt_release::sift_fsm_release_unpublished as *const (),
    fsm::rt_release::sift_fsm_release_unpublished_blocks as *const (),
    fsm::rt_release::sift_fsm_release_unpublished_blocks_quiet as *const (),
    fsm::rt_sweep::sift_fsm_mark_clean_init as *const (),
    fsm::rt_sweep::sift_fsm_note_orphans as *const (),
    fsm::rt_sweep::sift_fsm_sweep_orphans as *const (),
    mf::rt_parts::sift_manifest_check as *const (),
    mf::rt_parts::sift_manifest_read_col_delta as *const (),
    mf::rt_parts::sift_manifest_read_scopes as *const (),
    mf::rt_parts::sift_source_begin as *const (),
    mf::rt_parts::sift_source_close as *const (),
    mf::rt_parts::sift_source_next as *const (),
    mf::rt_edit::sift_manifest_merge as *const (),
    mf::rt_edit::sift_manifest_split as *const (),
    mf::rt_owners::sift_manifest_batch_begin as *const (),
    mf::rt_owners::sift_manifest_batch_end as *const (),
    mf::rt_owners::sift_manifest_batch_publish as *const (),
    mf::rt_owners::sift_manifest_batch_put as *const (),
    mf::rt_owners::sift_manifest_rehome_owners as *const (),
    mf::rt_read::sift_manifest_any_partition as *const (),
    mf::rt_read::sift_manifest_find_entry_ver as *const (),
    mf::rt_read::sift_manifest_find_key as *const (),
    mf::rt_read::sift_manifest_lock_pair as *const (),
    mf::rt_read::sift_manifest_lock_part as *const (),
    mf::rt_read::sift_manifest_route as *const (),
    mf::rt_read::sift_manifest_route_check as *const (),
    mf::rt_read::sift_manifest_walk_close as *const (),
    mf::rt_read::sift_manifest_walk_open as *const (),
    mf::rt_read::sift_manifest_walk_partitions as *const (),
    mf::rt_read::sift_mf_recheck_version as *const (),
    mf::rt_tail::sift_part_tail_read as *const (),
    mf::rt_tail::sift_part_tail_read_ver as *const (),
    mf::rt_tail::sift_part_tail_widen_l0_bounds as *const (),
    mf::rt_tail::sift_plan_ensure_hydrated as *const (),
    mf::rt_tail::sift_plan_has_l0 as *const (),
    mf::rt_tail::sift_plan_hydrate_tails as *const (),
    mf::rt_tail::sift_plan_hydrated_get as *const (),
    mf::rt_tail::sift_plan_hydrated_get_matching as *const (),
    mf::rt_tail::sift_plan_tail_stats as *const (),
    prog_vm_rt::sift_f2_choices as *const (),
    prog_vm_rt::sift_f2_progress_heap as *const (),
    prog_vm_rt::sift_f2_progress_parts as *const (),
    prog_vm_rt::sift_f2_progress_phase as *const (),
    prog_vm_rt::sift_f2_progress_scopes as *const (),
    prog_vm_rt::sift_f2_progress_scopes_done as *const (),
    prog_vm_rt::sift_f2_say_build as *const (),
    prog_vm_rt::sift_f2_say_maintain as *const (),
    prog_vm_rt::sift_f2_say_table_vacuum as *const (),
    prog_vm_rt::sift_f2_table_trace_begin as *const (),
    prog_vm_rt::sift_f2_trace_begin as *const (),
    prog_vm_rt::sift_f2_trace_end as *const (),
    prog_vm_rt::sift_f2_trace_phase as *const (),
    prog_vm_rt::sift_f2_trace_step as *const (),
    prog_vm_rt::sift_f2_vacuum_progress_total as *const (),
    rt::bulk::sift_bulk_abort as *const (),
    rt::bulk::sift_bulk_run_begin as *const (),
    rt::bulk::sift_bulk_run_eligible as *const (),
    rt::bulk::sift_bulk_run_file_private as *const (),
    rt::bulk::sift_bulk_run_fresh as *const (),
    rt::bulk::sift_bulk_run_set_building as *const (),
    rt::bulk::sift_bulk_run_start_fresh as *const (),
    rt::bulk::sift_f2_pages_write as *const (),
    rt::bulk::sift_fsm_try_bulk_extent as *const (),
    rt::io_meta::sift_blk_cover as *const (),
    rt::io_meta::sift_blk_covered as *const (),
    rt::io_meta::sift_blk_extend_logged as *const (),
    rt::io_meta::sift_ios_exec_slices as *const (),
    vm_xlog_rt::sift_mf_xlog_init_page as *const (),
    vm_xlog_rt::sift_vm_apply_clear as *const (),
    vm_xlog_rt::sift_vm_apply_clear_words as *const (),
    vm_xlog_rt::sift_vm_apply_set as *const (),
]);
