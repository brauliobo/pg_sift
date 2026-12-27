use sift_pg_table::host::ManifestHost;

pub(super) static TABLE: ManifestHost = ManifestHost {
    #[cfg(feature = "host-pg")]
    blk_new_inner: crate::f2::manifest::rt_io_meta::blk_new_inner,
    #[cfg(feature = "host-pg")]
    collect_range_inner: crate::f2::manifest::mf_rt_read::collect_range_inner,
    #[cfg(feature = "host-pg")]
    entry_current_inner: crate::f2::manifest::mf_rt_read::entry_current_inner,
    #[cfg(feature = "host-pg")]
    find_key_ver_inner: crate::f2::manifest::mf_rt_read::find_key_ver_inner,
    #[cfg(feature = "host-pg")]
    new_gen_inner: crate::f2::manifest::mf_rt_aux::new_gen_inner,
    #[cfg(feature = "host-pg")]
    newlog_end_inner: crate::f2::manifest::rt_io_meta::newlog_end_inner,
    #[cfg(feature = "host-pg")]
    newlog_page_inner: crate::f2::manifest::rt_io_meta::newlog_page_inner,
    #[cfg(feature = "host-pg")]
    part_tail_read_captured_inner: crate::f2::manifest::mf_rt_tail::part_tail_read_captured_inner,
    #[cfg(feature = "host-pg")]
    part_tail_read_chain_inner: crate::f2::manifest::mf_rt_tail::part_tail_read_chain_inner,
    #[cfg(feature = "host-pg")]
    part_tail_read_inner: crate::f2::manifest::mf_rt_tail::part_tail_read_inner,
    #[cfg(feature = "host-pg")]
    patch_next: crate::f2::manifest::col_delta_idx::patch_next,
    #[cfg(feature = "host-pg")]
    read_col_delta_inner: crate::f2::manifest::mf_rt_aux::read_col_delta_inner,
    #[cfg(feature = "host-pg")]
    read_dir_buf: crate::f2::manifest::mf_rt_read::read_dir_buf,
    #[cfg(feature = "host-pg")]
    read_parts_vec: crate::f2::manifest::mf_rt_aux::read_parts_vec,
    #[cfg(feature = "host-pg")]
    sift_bulk_abort: |w, holdoff| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe { crate::f2::manifest::rt_bulk::sift_bulk_abort(w.cast(), holdoff) }
    },
    #[cfg(feature = "host-pg")]
    sift_bulk_begin: |w, rel| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe { crate::f2::manifest::rt_bulk::sift_bulk_begin(w.cast(), rel) }
    },
    #[cfg(feature = "host-pg")]
    sift_bulk_end: |w| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe { crate::f2::manifest::rt_bulk::bulk_end_inner(&mut *w.cast()) }
    },
    #[cfg(feature = "host-pg")]
    sift_bulk_extend: crate::f2::manifest::rt_bulk::bulk_extend_inner,
    #[cfg(feature = "host-pg")]
    sift_bulk_page: |w, blk| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe { crate::f2::manifest::rt_bulk::bulk_page_inner(&mut *w.cast(), blk) }
    },
    #[cfg(feature = "host-pg")]
    sift_bulk_run_abort: |run| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe { crate::f2::manifest::rt_bulk::sift_bulk_run_abort(run.cast()) }
    },
    #[cfg(feature = "host-pg")]
    sift_bulk_run_begin: |rel, ext, next| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe {
            crate::f2::manifest::rt_bulk::bulk_run_begin_inner(rel, ext, next).map(|p| p.cast())
        }
    },
    #[cfg(feature = "host-pg")]
    sift_bulk_run_end: |run| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe { crate::f2::manifest::rt_bulk::bulk_run_end_inner(run.cast()) }
    },
    #[cfg(feature = "host-pg")]
    sift_bulk_run_fresh: |run, blk| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe { crate::f2::manifest::rt_bulk::sift_bulk_run_fresh(run.cast(), blk) }
    },
    #[cfg(feature = "host-pg")]
    sift_bulk_run_page: |run| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe { crate::f2::manifest::rt_bulk::bulk_run_page_inner(run.cast()) }
    },
    #[cfg(feature = "host-pg")]
    sift_bulk_run_write: |run, blk, page| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe { crate::f2::manifest::rt_bulk::bulk_run_write_inner(run.cast(), blk, page) }
    },
    #[cfg(feature = "host-pg")]
    sift_cdi_walk_group: crate::f2::manifest::fm_entry::sift_cdi_walk_group,
    #[cfg(feature = "host-pg")]
    sift_col_delta_admit: crate::f2::manifest::col_delta_core::sift_col_delta_admit,
    #[cfg(feature = "host-pg")]
    sift_col_delta_apply_cells: |cells, gm, attnum| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe {
            crate::f2::manifest::fm_entry::sift_col_delta_apply_cells(cells.cast(), gm, attnum)
        }
    },
    #[cfg(feature = "host-pg")]
    sift_col_delta_batch_add: crate::f2::manifest::fm_entry::sift_col_delta_batch_add,
    #[cfg(feature = "host-pg")]
    sift_col_delta_batch_free:
        crate::f2::manifest::col_delta_core::chain::sift_col_delta_batch_free,
    #[cfg(feature = "host-pg")]
    sift_col_delta_batch_split: crate::f2::manifest::fm_entry::sift_col_delta_batch_split,
    #[cfg(feature = "host-pg")]
    sift_col_delta_build_part_map: crate::f2::manifest::fm_entry::sift_col_delta_build_part_map,
    #[cfg(feature = "host-pg")]
    sift_col_delta_chain_append: crate::f2::manifest::fm_entry::sift_col_delta_chain_append,
    #[cfg(feature = "host-pg")]
    sift_col_delta_chain_free:
        crate::f2::manifest::col_delta_core::chain::sift_col_delta_chain_free,
    #[cfg(feature = "host-pg")]
    sift_col_delta_chain_read_pruned:
        crate::f2::manifest::fm_entry::sift_col_delta_chain_read_pruned,
    #[cfg(feature = "host-pg")]
    sift_col_delta_check_link:
        crate::f2::manifest::col_delta_core::chain::sift_col_delta_check_link,
    #[cfg(feature = "host-pg")]
    sift_col_delta_collect_record: crate::f2::manifest::fm_entry::sift_col_delta_collect_record,
    #[cfg(feature = "host-pg")]
    sift_col_delta_collected: crate::f2::manifest::col_delta_overlay::sift_col_delta_collected,
    #[cfg(feature = "host-pg")]
    sift_col_delta_collector_free:
        crate::f2::manifest::col_delta_overlay::sift_col_delta_collector_free,
    #[cfg(feature = "host-pg")]
    sift_col_delta_collector_new: crate::f2::manifest::fm_entry::sift_col_delta_collector_new,
    #[cfg(feature = "host-pg")]
    sift_col_delta_collector_page:
        crate::f2::manifest::col_delta_overlay::sift_col_delta_collector_page,
    #[cfg(feature = "host-pg")]
    sift_col_delta_collector_set_cut:
        crate::f2::manifest::col_delta_overlay::sift_col_delta_collector_set_cut,
    #[cfg(feature = "host-pg")]
    sift_col_delta_decode_col: crate::f2::manifest::col_delta_core::sift_col_delta_decode_col,
    #[cfg(feature = "host-pg")]
    sift_col_delta_decode_move: crate::f2::manifest::col_delta_batch::sift_col_delta_decode_move,
    #[cfg(feature = "host-pg")]
    sift_col_delta_encode: crate::f2::manifest::col_delta_core::sift_col_delta_encode,
    #[cfg(feature = "host-pg")]
    sift_col_delta_find_row: crate::f2::manifest::col_delta_overlay::iter::sift_col_delta_find_row,
    #[cfg(feature = "host-pg")]
    sift_col_delta_gran_map: crate::f2::manifest::col_delta_overlay::iter::sift_col_delta_gran_map,
    #[cfg(feature = "host-pg")]
    sift_col_delta_judge: crate::f2::manifest::fm_entry::sift_col_delta_judge,
    #[cfg(feature = "host-pg")]
    sift_col_delta_page_append:
        crate::f2::manifest::col_delta_core::chain::sift_col_delta_page_append,
    #[cfg(feature = "host-pg")]
    sift_col_delta_page_check:
        crate::f2::manifest::col_delta_core::chain::sift_col_delta_page_check,
    #[cfg(feature = "host-pg")]
    sift_col_delta_page_init: crate::f2::manifest::col_delta_core::chain::sift_col_delta_page_init,
    #[cfg(feature = "host-pg")]
    sift_col_delta_part_map_context: crate::f2::manifest::fm_entry::sift_col_delta_part_map_context,
    #[cfg(feature = "host-pg")]
    sift_col_delta_part_map_hold_in: crate::f2::manifest::fm_entry::sift_col_delta_part_map_hold_in,
    #[cfg(feature = "host-pg")]
    sift_col_delta_part_map_merge: crate::f2::manifest::fm_entry::sift_col_delta_part_map_merge,
    #[cfg(feature = "host-pg")]
    sift_col_delta_part_map_share: crate::f2::manifest::fm_entry::sift_col_delta_part_map_share,
    #[cfg(feature = "host-pg")]
    sift_col_delta_patches_all:
        crate::f2::manifest::col_delta_overlay::iter::sift_col_delta_patches_all,
    #[cfg(feature = "host-pg")]
    sift_col_delta_patches_of:
        crate::f2::manifest::col_delta_overlay::iter::sift_col_delta_patches_of,
    #[cfg(feature = "host-pg")]
    sift_col_delta_payload_bytes: crate::f2::manifest::col_delta_core::sift_col_delta_payload_bytes,
    #[cfg(feature = "host-pg")]
    sift_col_delta_rec_check: crate::f2::manifest::col_delta_core::sift_col_delta_rec_check,
    #[cfg(feature = "host-pg")]
    sift_col_delta_rec_rows: crate::f2::manifest::col_delta_batch::sift_col_delta_rec_rows,
    #[cfg(feature = "host-pg")]
    sift_col_delta_recs_init: crate::f2::manifest::col_delta_batch::sift_col_delta_recs_init,
    #[cfg(feature = "host-pg")]
    sift_col_delta_recs_init_hdrs:
        crate::f2::manifest::col_delta_batch::sift_col_delta_recs_init_hdrs,
    #[cfg(feature = "host-pg")]
    sift_col_delta_recs_next: crate::f2::manifest::col_delta_batch::sift_col_delta_recs_next,
    #[cfg(feature = "host-pg")]
    sift_col_delta_run_feed: crate::f2::manifest::col_delta_batch::sift_col_delta_run_feed,
    #[cfg(feature = "host-pg")]
    sift_col_delta_run_init: crate::f2::manifest::col_delta_batch::sift_col_delta_run_init,
    #[cfg(feature = "host-pg")]
    sift_col_delta_stage_add: crate::f2::manifest::fm_entry::sift_col_delta_stage_add,
    #[cfg(feature = "host-pg")]
    sift_col_delta_stage_book: crate::f2::manifest::fm_entry::sift_col_delta_stage_book,
    #[cfg(feature = "host-pg")]
    sift_col_delta_stage_coalesce:
        crate::f2::manifest::col_delta_coalesce::sift_col_delta_stage_coalesce,
    #[cfg(feature = "host-pg")]
    sift_col_delta_stage_compact: crate::f2::manifest::fm_entry::sift_col_delta_stage_compact,
    #[cfg(feature = "host-pg")]
    sift_col_delta_stage_drop_sub: crate::f2::manifest::fm_entry::sift_col_delta_stage_drop_sub,
    #[cfg(feature = "host-pg")]
    sift_col_delta_stage_free:
        crate::f2::manifest::col_delta_core::stage::sift_col_delta_stage_free,
    #[cfg(feature = "host-pg")]
    sift_col_delta_stage_holds_in:
        crate::f2::manifest::col_delta_core::stage::sift_col_delta_stage_holds_in,
    #[cfg(feature = "host-pg")]
    sift_col_delta_stage_normalize_top:
        crate::f2::manifest::col_delta_core::stage::sift_col_delta_stage_normalize_top,
};
