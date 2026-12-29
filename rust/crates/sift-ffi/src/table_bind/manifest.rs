use sift_pg_table::host::ManifestHost;
pub(super) static TABLE: ManifestHost = ManifestHost {
    blk_new_inner: crate::f2::manifest::rt::io_meta::blk_new_inner,
    collect_range_inner: crate::f2::manifest::mf::rt_read::collect_range_inner,
    entry_current_inner: crate::f2::manifest::mf::rt_read::entry_current_inner,
    find_key_ver_inner: crate::f2::manifest::mf::rt_read::find_key_ver_inner,
    new_gen_inner: crate::f2::manifest::mf::rt_parts::new_gen_inner,
    newlog_end_inner: crate::f2::manifest::rt::io_meta::newlog_end_inner,
    newlog_page_inner: crate::f2::manifest::rt::io_meta::newlog_page_inner,
    part_tail_read_captured_inner: crate::f2::manifest::mf::rt_tail::part_tail_read_captured_inner,
    part_tail_read_chain_inner: crate::f2::manifest::mf::rt_tail::part_tail_read_chain_inner,
    part_tail_read_inner: crate::f2::manifest::mf::rt_tail::part_tail_read_inner,
    patch_next: crate::f2::manifest::col_delta_idx::patch_next,
    read_col_delta_inner: crate::f2::manifest::mf::rt_parts::read_col_delta_inner,
    read_dir_buf: crate::f2::manifest::mf::rt_read::read_dir_buf,
    read_parts_vec: crate::f2::manifest::mf::rt_parts::read_parts_vec,
    sift_bulk_abort: |w, holdoff| unsafe {
        crate::f2::manifest::rt::bulk::sift_bulk_abort(w.cast(), holdoff)
    },
    sift_bulk_begin: |w, rel| unsafe {
        crate::f2::manifest::rt::bulk::sift_bulk_begin(w.cast(), rel)
    },
    sift_bulk_end: |w| unsafe { crate::f2::manifest::rt::bulk::bulk_end_inner(&mut *w.cast()) },
    sift_bulk_extend: crate::f2::manifest::rt::bulk::bulk_extend_inner,
    sift_bulk_page: |w, blk| unsafe {
        crate::f2::manifest::rt::bulk::bulk_page_inner(&mut *w.cast(), blk)
    },
    sift_bulk_run_abort: |run| unsafe {
        crate::f2::manifest::rt::bulk::sift_bulk_run_abort(run.cast())
    },
    sift_bulk_run_begin: |rel, ext, next| unsafe {
        crate::f2::manifest::rt::bulk::bulk_run_begin_inner(rel, ext, next).map(|p| p.cast())
    },
    sift_bulk_run_end: |run| unsafe {
        crate::f2::manifest::rt::bulk::bulk_run_end_inner(run.cast())
    },
    sift_bulk_run_fresh: |run, blk| unsafe {
        crate::f2::manifest::rt::bulk::sift_bulk_run_fresh(run.cast(), blk)
    },
    sift_bulk_run_page: |run| unsafe {
        crate::f2::manifest::rt::bulk::bulk_run_page_inner(run.cast())
    },
    sift_bulk_run_write: |run, blk, page| unsafe {
        crate::f2::manifest::rt::bulk::bulk_run_write_inner(run.cast(), blk, page)
    },
    sift_cdi_walk_group: crate::f2::manifest::fm_entry::sift_cdi_walk_group,
    sift_col_delta_admit: crate::f2::manifest::col_delta::sift_col_delta_admit,
    sift_col_delta_apply_cells: |cells, gm, attnum| unsafe {
        crate::f2::manifest::fm_entry::sift_col_delta_apply_cells(cells.cast(), gm, attnum)
    },
    sift_col_delta_batch_add: crate::f2::manifest::fm_entry::sift_col_delta_batch_add,
    sift_col_delta_batch_free: crate::f2::manifest::col_delta::chain::sift_col_delta_batch_free,
    sift_col_delta_batch_split: crate::f2::manifest::fm_entry::sift_col_delta_batch_split,
    sift_col_delta_build_part_map: crate::f2::manifest::fm_entry::sift_col_delta_build_part_map,
    sift_col_delta_chain_append: crate::f2::manifest::fm_entry::sift_col_delta_chain_append,
    sift_col_delta_chain_free: crate::f2::manifest::col_delta::chain::sift_col_delta_chain_free,
    sift_col_delta_chain_read_pruned:
        crate::f2::manifest::fm_entry::sift_col_delta_chain_read_pruned,
    sift_col_delta_check_link: crate::f2::manifest::col_delta::chain::sift_col_delta_check_link,
    sift_col_delta_collect_record: crate::f2::manifest::fm_entry::sift_col_delta_collect_record,
    sift_col_delta_collected: crate::f2::manifest::col_delta_overlay::sift_col_delta_collected,
    sift_col_delta_collector_free:
        crate::f2::manifest::col_delta_overlay::sift_col_delta_collector_free,
    sift_col_delta_collector_new: crate::f2::manifest::fm_entry::sift_col_delta_collector_new,
    sift_col_delta_collector_page:
        crate::f2::manifest::col_delta_overlay::sift_col_delta_collector_page,
    sift_col_delta_collector_set_cut:
        crate::f2::manifest::col_delta_overlay::sift_col_delta_collector_set_cut,
    sift_col_delta_decode_col: crate::f2::manifest::col_delta::sift_col_delta_decode_col,
    sift_col_delta_decode_move: crate::f2::manifest::col_delta_batch::sift_col_delta_decode_move,
    sift_col_delta_encode: crate::f2::manifest::col_delta::sift_col_delta_encode,
    sift_col_delta_find_row: crate::f2::manifest::col_delta_overlay::iter::sift_col_delta_find_row,
    sift_col_delta_gran_map: crate::f2::manifest::col_delta_overlay::iter::sift_col_delta_gran_map,
    sift_col_delta_judge: crate::f2::manifest::fm_entry::sift_col_delta_judge,
    sift_col_delta_page_append: crate::f2::manifest::col_delta::chain::sift_col_delta_page_append,
    sift_col_delta_page_check: crate::f2::manifest::col_delta::chain::sift_col_delta_page_check,
    sift_col_delta_page_init: crate::f2::manifest::col_delta::chain::sift_col_delta_page_init,
    sift_col_delta_part_map_context: crate::f2::manifest::fm_entry::sift_col_delta_part_map_context,
    sift_col_delta_part_map_hold_in: crate::f2::manifest::fm_entry::sift_col_delta_part_map_hold_in,
    sift_col_delta_part_map_merge: crate::f2::manifest::fm_entry::sift_col_delta_part_map_merge,
    sift_col_delta_part_map_share: crate::f2::manifest::fm_entry::sift_col_delta_part_map_share,
    sift_col_delta_patches_all:
        crate::f2::manifest::col_delta_overlay::iter::sift_col_delta_patches_all,
    sift_col_delta_patches_of:
        crate::f2::manifest::col_delta_overlay::iter::sift_col_delta_patches_of,
    sift_col_delta_payload_bytes: crate::f2::manifest::col_delta::sift_col_delta_payload_bytes,
    sift_col_delta_rec_check: crate::f2::manifest::col_delta::sift_col_delta_rec_check,
    sift_col_delta_rec_rows: crate::f2::manifest::col_delta_batch::sift_col_delta_rec_rows,
    sift_col_delta_recs_init: crate::f2::manifest::col_delta_batch::sift_col_delta_recs_init,
    sift_col_delta_recs_init_hdrs:
        crate::f2::manifest::col_delta_batch::sift_col_delta_recs_init_hdrs,
    sift_col_delta_recs_next: crate::f2::manifest::col_delta_batch::sift_col_delta_recs_next,
    sift_col_delta_run_feed: crate::f2::manifest::col_delta_batch::sift_col_delta_run_feed,
    sift_col_delta_run_init: crate::f2::manifest::col_delta_batch::sift_col_delta_run_init,
    sift_col_delta_stage_add: crate::f2::manifest::fm_entry::sift_col_delta_stage_add,
    sift_col_delta_stage_book: crate::f2::manifest::fm_entry::sift_col_delta_stage_book,
    sift_col_delta_stage_coalesce:
        crate::f2::manifest::col_delta_coalesce::sift_col_delta_stage_coalesce,
    sift_col_delta_stage_compact: crate::f2::manifest::fm_entry::sift_col_delta_stage_compact,
    sift_col_delta_stage_drop_sub: crate::f2::manifest::fm_entry::sift_col_delta_stage_drop_sub,
    sift_col_delta_stage_free: crate::f2::manifest::col_delta::stage::sift_col_delta_stage_free,
    sift_col_delta_stage_holds_in:
        crate::f2::manifest::col_delta::stage::sift_col_delta_stage_holds_in,
    sift_col_delta_stage_normalize_top:
        crate::f2::manifest::col_delta::stage::sift_col_delta_stage_normalize_top,
};
