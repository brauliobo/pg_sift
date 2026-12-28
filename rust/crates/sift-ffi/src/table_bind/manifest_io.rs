use sift_pg_table::host::ManifestBHost;
pub(super) static TABLE: ManifestBHost = ManifestBHost {
    #[cfg(feature = "host-pg")]
    sift_col_delta_stage_part_bytes:
        crate::f2::manifest::col_delta::stage::sift_col_delta_stage_part_bytes,
    #[cfg(feature = "host-pg")]
    sift_col_delta_stage_promote_sub:
        crate::f2::manifest::col_delta::stage::sift_col_delta_stage_promote_sub,
    #[cfg(feature = "host-pg")]
    sift_col_delta_stage_release: crate::f2::manifest::fm_entry::sift_col_delta_stage_release,
    #[cfg(feature = "host-pg")]
    sift_f2_cddir_handle_error: crate::f2::manifest::mf::rt_tail::sift_f2_cddir_handle_error,
    #[cfg(feature = "host-pg")]
    sift_f2_inspect_partitions: crate::f2::manifest::rt::inspect::sift_f2_inspect_partitions,
    #[cfg(feature = "host-pg")]
    sift_f2_pg_blk_read_try: crate::f2::manifest::core_f2_wrap::sift_f2_pg_blk_read_try,
    #[cfg(feature = "host-pg")]
    sift_f2_pg_buf_blkno: crate::f2::manifest::core_f2_wrap::sift_f2_pg_buf_blkno,
    #[cfg(feature = "host-pg")]
    sift_f2_pg_buf_page: crate::f2::manifest::core_f2_wrap::sift_f2_pg_buf_page,
    #[cfg(feature = "host-pg")]
    sift_f2_pg_buf_unlock_release: crate::f2::manifest::core_f2_wrap::sift_f2_pg_buf_unlock_release,
    #[cfg(feature = "host-pg")]
    sift_f2_pg_col_meta_lock_try: crate::f2::manifest::core_f2_wrap::sift_f2_pg_col_meta_lock_try,
    #[cfg(feature = "host-pg")]
    sift_f2_pg_col_meta_read_try: crate::f2::manifest::core_f2_wrap::sift_f2_pg_col_meta_read_try,
    #[cfg(feature = "host-pg")]
    sift_f2_pg_page_expect_try: crate::f2::manifest::core_f2_wrap::sift_f2_pg_page_expect_try,
    #[cfg(feature = "host-pg")]
    sift_f2_pg_rel_needs_wal: crate::f2::manifest::core_f2_wrap::sift_f2_pg_rel_needs_wal,
    #[cfg(feature = "host-pg")]
    sift_f2_pg_xlog_finish_try: crate::f2::manifest::core_f2_wrap::sift_f2_pg_xlog_finish_try,
    #[cfg(feature = "host-pg")]
    sift_f2_pg_xlog_register_try: crate::f2::manifest::core_f2_wrap::sift_f2_pg_xlog_register_try,
    #[cfg(feature = "host-pg")]
    sift_f2_pg_xlog_start_try: crate::f2::manifest::core_f2_wrap::sift_f2_pg_xlog_start_try,
    #[cfg(feature = "host-pg")]
    sift_f2_vacuum_progress_begin: crate::f2::manifest::prog_vm_rt::sift_f2_vacuum_progress_begin,
    #[cfg(feature = "host-pg")]
    sift_f2_vacuum_progress_dead: crate::f2::manifest::prog_vm_rt::sift_f2_vacuum_progress_dead,
    #[cfg(feature = "host-pg")]
    sift_f2_vacuum_progress_end: crate::f2::manifest::prog_vm_rt::sift_f2_vacuum_progress_end,
    #[cfg(feature = "host-pg")]
    sift_f2_vacuum_progress_indexes:
        crate::f2::manifest::prog_vm_rt::sift_f2_vacuum_progress_indexes,
    #[cfg(feature = "host-pg")]
    sift_f2_vacuum_progress_phase: crate::f2::manifest::prog_vm_rt::sift_f2_vacuum_progress_phase,
    #[cfg(feature = "host-pg")]
    sift_f2_vacuum_progress_scanned:
        crate::f2::manifest::prog_vm_rt::sift_f2_vacuum_progress_scanned,
    #[cfg(feature = "host-pg")]
    sift_fsm_alloc: crate::f2::manifest::fsm::rt::sift_fsm_alloc,
    #[cfg(feature = "host-pg")]
    sift_fsm_alloc_meta_page: crate::f2::manifest::fsm::rt_release::sift_fsm_alloc_meta_page,
    #[cfg(feature = "host-pg")]
    sift_fsm_alloc_stream: crate::f2::manifest::fsm::rt::sift_fsm_alloc_stream,
    #[cfg(feature = "host-pg")]
    sift_fsm_cache_discard_rel: crate::f2::manifest::fsm::rt_release::sift_fsm_cache_discard_rel,
    #[cfg(feature = "host-pg")]
    sift_fsm_meta_has_spare: crate::f2::manifest::fsm::rt_slab::sift_fsm_meta_has_spare,
    #[cfg(feature = "host-pg")]
    sift_fsm_note_orphans: crate::f2::manifest::fsm::rt_sweep::sift_fsm_note_orphans,
    #[cfg(feature = "host-pg")]
    sift_fsm_reclaim: crate::f2::manifest::fsm::rt_release::sift_fsm_reclaim,
    #[cfg(feature = "host-pg")]
    sift_fsm_reclaim_exclusive: crate::f2::manifest::fsm::rt_release::sift_fsm_reclaim_exclusive,
    #[cfg(feature = "host-pg")]
    sift_fsm_release_quiet: crate::f2::manifest::fsm::release_guard::sift_fsm_release_quiet,
    #[cfg(feature = "host-pg")]
    sift_fsm_stats_fast: crate::f2::manifest::fsm::entry::sift_fsm_stats_fast,
    #[cfg(feature = "host-pg")]
    sift_fsm_tail_shrink: crate::f2::manifest::fsm::entry::sift_fsm_tail_shrink,
    #[cfg(feature = "host-pg")]
    sift_manifest_batch_expect: crate::f2::manifest::batch::sift_manifest_batch_expect,
    #[cfg(feature = "host-pg")]
    sift_manifest_batch_put: crate::f2::manifest::mf::rt_owners::sift_manifest_batch_put,
    #[cfg(feature = "host-pg")]
    sift_manifest_batch_retire: crate::f2::manifest::batch::sift_manifest_batch_retire,
    #[cfg(feature = "host-pg")]
    sift_manifest_commit: crate::f2::manifest::mf::rt_write::sift_manifest_commit,
    #[cfg(feature = "host-pg")]
    sift_manifest_read_col_delta: crate::f2::manifest::mf::rt_parts::sift_manifest_read_col_delta,
    #[cfg(feature = "host-pg")]
    sift_manifest_walk_close: crate::f2::manifest::mf::rt_read::sift_manifest_walk_close,
    #[cfg(feature = "host-pg")]
    sift_manifest_walk_open: crate::f2::manifest::mf::rt_read::sift_manifest_walk_open,
    #[cfg(feature = "host-pg")]
    sift_manifest_walk_partitions: crate::f2::manifest::mf::rt_read::sift_manifest_walk_partitions,
    #[cfg(feature = "host-pg")]
    sift_mf_pg_page_expect_snap_try: |rel, page, blk, ptype, generation, part_id, snap_ver, err| unsafe {
        crate::f2::manifest::core_f2_wrap_mf::sift_mf_pg_page_expect_snap_try(
            crate::f2::manifest::core_f2_wrap_mf::SiftMfPgPageExpectSnapTryArgs {
                rel,
                page,
                blk,
                ptype,
                generation,
                part_id,
                snap_ver,
                err,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_page_init_part: crate::f2::manifest::rt::io_meta::sift_page_init_part,
    #[cfg(feature = "host-pg")]
    sift_page_seal: crate::f2::manifest::core_io::sift_page_seal,
    #[cfg(feature = "host-pg")]
    sift_page_sum_ok: crate::f2::manifest::core_io::sift_page_sum_ok,
    #[cfg(feature = "host-pg")]
    sift_part_tail_apply: crate::f2::manifest::tail_xlog::sift_part_tail_apply,
    #[cfg(feature = "host-pg")]
    sift_part_tail_commit_heads: crate::f2::manifest::mf::rt_parts::sift_part_tail_commit_heads,
    #[cfg(feature = "host-pg")]
    sift_part_tail_page_check: crate::f2::manifest::mf::rt_tail::sift_part_tail_page_check,
    #[cfg(feature = "host-pg")]
    sift_part_tail_read_chain: crate::f2::manifest::mf::rt_tail::sift_part_tail_read_chain,
    #[cfg(feature = "host-pg")]
    sift_part_tail_read_chain_at: crate::f2::manifest::mf::rt_tail::sift_part_tail_read_chain_at,
    #[cfg(feature = "host-pg")]
    sift_part_tail_read_current: crate::f2::manifest::mf::rt_tail::sift_part_tail_read_current,
    #[cfg(feature = "host-pg")]
    sift_r3_lru_hold: crate::f2::manifest::fm::sift_r3_lru_hold,
    #[cfg(feature = "host-pg")]
    sift_rs_col_delta_batch_add: crate::f2::manifest::col_delta::chain::sift_rs_col_delta_batch_add,
    #[cfg(feature = "host-pg")]
    sift_rs_col_delta_collect_page: |c,
                                     page,
                                     from_used,
                                     to_used,
                                     part_gen,
                                     ngranules,
                                     granule,
                                     ops,
                                     why,
                                     out_ok| unsafe {
        crate::f2::manifest::col_delta_overlay::sift_rs_col_delta_collect_page(
            crate::f2::manifest::col_delta_overlay::SiftRsColDeltaCollectPageArgs {
                c,
                page,
                from_used,
                to_used,
                part_gen,
                ngranules,
                granule,
                ops,
                why,
                out_ok,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_rs_col_delta_collect_page_by_gen:
        crate::f2::manifest::col_delta_overlay::sift_rs_col_delta_collect_page_by_gen,
    #[cfg(feature = "host-pg")]
    sift_rs_col_delta_collector_new:
        crate::f2::manifest::col_delta_overlay::sift_rs_col_delta_collector_new,
    #[cfg(feature = "host-pg")]
    sift_rs_col_delta_page_cut: crate::f2::manifest::col_delta_overlay::sift_rs_col_delta_page_cut,
    #[cfg(feature = "host-pg")]
    sift_rs_col_delta_page_summary:
        crate::f2::manifest::col_delta::chain::sift_rs_col_delta_page_summary,
    #[cfg(feature = "host-pg")]
    sift_rs_col_delta_part_map_take:
        crate::f2::manifest::col_delta_overlay::map::sift_rs_col_delta_part_map_take,
    #[cfg(feature = "host-pg")]
    sift_rs_col_delta_stage_by_part:
        crate::f2::manifest::col_delta::stage::sift_rs_col_delta_stage_by_part,
    #[cfg(feature = "host-pg")]
    sift_rs_col_delta_stage_release:
        crate::f2::manifest::col_delta::stage::sift_rs_col_delta_stage_release,
    #[cfg(feature = "host-pg")]
    sift_source_begin: crate::f2::manifest::mf::rt_parts::sift_source_begin,
    #[cfg(feature = "host-pg")]
    sift_source_close: crate::f2::manifest::mf::rt_parts::sift_source_close,
    #[cfg(feature = "host-pg")]
    sift_source_next: crate::f2::manifest::mf::rt_parts::sift_source_next,
    #[cfg(feature = "host-pg")]
    sift_standby_recycled: crate::f2::manifest::rt::io_meta::sift_standby_recycled,
    #[cfg(feature = "host-pg")]
    sift_vis_f2_manifest_now: crate::f2::manifest::fm_entry::sift_vis_f2_manifest_now,
    #[cfg(feature = "host-pg")]
    sift_xlog_catch_release: crate::f2::manifest::rt::io_meta::sift_xlog_catch_release,
    #[cfg(feature = "host-pg")]
    struct_read_end_inner: crate::f2::manifest::mf::rt_read::struct_read_end_inner,
    #[cfg(feature = "host-pg")]
    struct_read_push_inner: crate::f2::manifest::mf::rt_read::struct_read_push_inner,
    #[cfg(feature = "host-pg")]
    xlog_done_inner: crate::f2::manifest::rt::io_meta::xlog_done_inner,
};
