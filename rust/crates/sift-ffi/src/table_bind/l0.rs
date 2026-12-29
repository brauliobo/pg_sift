use sift_pg_table::host::L0Host;
pub(super) static TABLE: L0Host = L0Host {
    sift_cache_adopt_in_raw: crate::f2::storage::l0::gbuf::sift_cache_adopt_in_raw,
    sift_del_bulk: crate::f2::storage::l0::del::sift_del_bulk,
    sift_del_route: crate::f2::storage::l0::del::route_slab::sift_del_route,
    sift_del_route_finish: crate::f2::storage::l0::del::route_slab::sift_del_route_finish,
    sift_dv_consolidate: crate::f2::storage::l0::delvec::api::sift_dv_consolidate,
    sift_dv_find: crate::f2::storage::l0::delvec::dv_exports::sift_dv_find,
    sift_dv_mask64: crate::f2::storage::l0::delvec::api::sift_dv_mask64,
    sift_dv_settle_due: crate::f2::storage::l0::delvec::dv_exports::sift_dv_settle_due,
    sift_dv_settle_part: crate::f2::storage::l0::delvec::api::sift_dv_settle_part,
    sift_f2_gbuf_bytes: crate::f2::storage::l0::gbuf::gbuf::sift_f2_gbuf_bytes,
    sift_f2_gbuf_load_maint: crate::f2::storage::l0::gbuf::slice::sift_f2_gbuf_load_maint,
    sift_f2_gbuf_ref: crate::f2::storage::l0::gbuf::gbuf::sift_f2_gbuf_ref,
    sift_f2_gbuf_row_of: crate::f2::storage::l0::gbuf::gbuf::sift_f2_gbuf_row_of,
    sift_f2_gbuf_unref: crate::f2::storage::l0::gbuf::gbuf::sift_f2_gbuf_unref,
    sift_f2_pin_cache_off: crate::f2::storage::l0::gbuf::pin_cache::sift_f2_pin_cache_off,
    sift_l0_dir_pages: crate::f2::storage::l0::ops::l0_api::sift_l0_dir_pages,
    sift_l0_lock_range: crate::f2::storage::l0::ops::l0_api::sift_l0_lock_range,
    sift_l0_slab_flush: crate::f2::storage::l0::ops::l0_api::sift_l0_slab_flush,
    sift_l0_slab_is_dir: crate::f2::storage::l0::ops::l0_api::sift_l0_slab_is_dir,
    sift_l0_slab_rows: crate::f2::storage::l0::ops::slab::sift_l0_slab_rows,
    sift_part_spec_stamp: crate::f2::storage::l0::ops::stage::stage_exports::sift_part_spec_stamp,
    sift_pdel_idx_free: |px| unsafe {
        crate::f2::storage::l0::del::pend::stamp::sift_pdel_idx_free(px.cast())
    },
    sift_pend_del_stamp: crate::f2::storage::l0::del::sift_pend_del_stamp,
    sift_r3_del_manifest_find_entry_try: |rel, part_id, key_lo, out, found_out, err| unsafe {
        crate::f2::storage::l0::del::pg_hooks::sift_r3_del_manifest_find_entry_try(
            rel,
            part_id,
            key_lo,
            out.cast(),
            found_out,
            err,
        )
    },
    sift_r3_dv_refresh_desc:
        crate::f2::storage::l0::delvec::dv_delta_exports::sift_r3_dv_refresh_desc,
    sift_r3_gbuf_cell: |rel, gb_p, phys, kind, row, cell, out_decoded, err| unsafe {
        crate::f2::storage::l0::gbuf::gbuf::sift_r3_gbuf_cell(
            crate::f2::storage::l0::gbuf::gbuf::SiftR3GbufCellArgs {
                rel,
                gb_p,
                phys,
                kind,
                row,
                cell: cell.cast(),
                out_decoded,
                err,
            },
        )
    },
    sift_r3_gbuf_decode: crate::f2::storage::l0::gbuf::gbuf::sift_r3_gbuf_decode,
    sift_r3_gbuf_tids: crate::f2::storage::l0::gbuf::gbuf::sift_r3_gbuf_tids,
    sift_r3_l0_pace_pay_try: crate::f2::storage::l0::ops::pg::l0::sift_r3_l0_pace_pay_try,
    sift_r3_l0_slab_read_full: |rel,
                                part_id,
                                head,
                                rb,
                                spec,
                                snap,
                                tid,
                                want_cols,
                                pages,
                                npages,
                                out,
                                err| unsafe {
        crate::f2::storage::l0::ops::slab::append::sift_r3_l0_slab_read_full(
            rel,
            part_id,
            head,
            rb,
            spec,
            snap,
            crate::f2::storage::l0::ops::slab::append::SiftR3L0SlabReadFullArgs {
                tid,
                want_cols,
                pages,
                npages,
                out,
                err,
            },
        )
    },
    sift_r3_pdel_idx_build: |tids, n, out| unsafe {
        crate::f2::storage::l0::del::pend::stamp::sift_r3_pdel_idx_build(tids, n, out.cast())
    },
    sift_r3_pend_del_read_chain: |rel,
                                  part_id,
                                  head,
                                  settled,
                                  n_out,
                                  pages_out,
                                  npages_out,
                                  snap,
                                  do_trim,
                                  released,
                                  nreleased,
                                  out,
                                  err| {
        unsafe {
            crate::f2::storage::l0::del::pend::stamp::sift_r3_pend_del_read_chain(
                rel,
                part_id,
                head,
                settled,
                n_out,
                pages_out,
                crate::f2::storage::l0::del::pend::stamp::SiftR3PendDelReadChainArgs {
                    npages_out,
                    snap: snap.cast(),
                    do_trim,
                    released,
                    nreleased,
                    out,
                    err,
                },
            )
        }
    },
    sift_r3_pin_dv_granule: crate::f2::storage::l0::gbuf::dv::sift_r3_pin_dv_granule,
    sift_r3_pin_granule_tids: crate::f2::storage::l0::gbuf::gbuf::sift_r3_pin_granule_tids,
    sift_r3_pin_open: crate::f2::storage::l0::gbuf::pin_cache::sift_r3_pin_open,
    sift_r3_pin_tidx: crate::f2::storage::l0::gbuf::gbuf::sift_r3_pin_tidx,
    sift_r3_rb_ctx_delete: crate::f2::storage::l0::rowbuf::sift_r3_rb_ctx_delete,
    sift_r3_rb_ctx_reset: crate::f2::storage::l0::rowbuf::sift_r3_rb_ctx_reset,
    sift_r3_row_key: |spec, cells, tid, has_tid, key, err| unsafe {
        crate::f2::storage::l0::rowbuf::buf_granule::sift_r3_row_key(
            spec.cast(),
            cells.cast(),
            tid,
            has_tid,
            key,
            err,
        )
    },
    sift_r3_rowbuf_new_named: |spec, name, out, err| unsafe {
        crate::f2::storage::l0::rowbuf::buf_granule::sift_r3_rowbuf_new_named(
            spec.cast(),
            name,
            out,
            err,
        )
    },
    sift_r3_stage_add: |rel, st, key, tid, by, cells, elem, err| unsafe {
        crate::f2::storage::l0::ops::stage::stage_exports::sift_r3_stage_add(
            crate::f2::storage::l0::ops::stage::stage_exports::SiftR3StageAddArgs {
                rel,
                st,
                key,
                tid,
                by,
                cells,
                elem,
                err,
            },
        )
    },
    sift_r3_stage_add_batch: |rel, st, n, keys, tids, by, cells, elem, err| unsafe {
        crate::f2::storage::l0::ops::stage::stage_exports::tail::sift_r3_stage_add_batch(
            crate::f2::storage::l0::ops::stage::stage_exports::tail::SiftR3StageAddBatchArgs {
                rel,
                st,
                n,
                keys,
                tids,
                by,
                cells,
                elem,
                err,
            },
        )
    },
    sift_r3_stage_cancel_tid:
        crate::f2::storage::l0::ops::stage::stage_exports::tail::sift_r3_stage_cancel_tid,
    sift_r3_stage_delete:
        crate::f2::storage::l0::ops::stage::stage_exports::tail::sift_r3_stage_delete,
    sift_r3_stage_delete_spec_abort:
        crate::f2::storage::l0::ops::stage::stage_exports::tail::sift_r3_stage_delete_spec_abort,
    sift_r3_stage_delete_update:
        crate::f2::storage::l0::ops::stage::stage_exports::tail::sift_r3_stage_delete_update,
    sift_r3_stage_discard: crate::f2::storage::l0::ops::stage::stage_exports::sift_r3_stage_discard,
    sift_r3_stage_find_insert:
        crate::f2::storage::l0::ops::stage::stage_exports::tail::sift_r3_stage_find_insert,
    sift_r3_stage_flush:
        crate::f2::storage::l0::ops::stage::stage_exports::tail::sift_r3_stage_flush,
    sift_r3_stage_flush_host_pending:
        crate::f2::storage::l0::ops::stage::stage_exports::tail::sift_r3_stage_flush_host_pending,
    sift_r3_stage_flush_with_deletes:
        crate::f2::storage::l0::ops::stage::stage_exports::tail::sift_r3_stage_flush_with_deletes,
    sift_r3_stage_get: crate::f2::storage::l0::ops::stage::stage_exports::sift_r3_stage_get,
    sift_r3_stage_holds_in:
        crate::f2::storage::l0::ops::stage::stage_exports::tail::sift_r3_stage_holds_in,
    sift_r3_stage_note_uncommitted_layout:
        crate::f2::storage::l0::ops::stage::flush::sift_r3_stage_note_uncommitted_layout,
    sift_r3_stage_rows_among:
        crate::f2::storage::l0::ops::stage::stage_exports::tail::sift_r3_stage_rows_among,
    sift_rowbuf_free: crate::f2::storage::l0::rowbuf::buf_granule::sift_rowbuf_free,
    sift_rowbuf_set_tid: crate::f2::storage::l0::rowbuf::buf_granule::sift_rowbuf_set_tid,
    sift_stage_bulk_budget:
        crate::f2::storage::l0::ops::stage::stage_exports::sift_stage_bulk_budget,
    sift_stage_conflict_in: crate::f2::storage::l0::ops::stage::api::sift_stage_conflict_in,
    sift_stage_delete_sub: crate::f2::storage::l0::ops::stage::del::sift_stage_delete_sub,
    sift_stage_find_delete: crate::f2::storage::l0::ops::stage::del::sift_stage_find_delete,
    sift_stage_has_pending:
        crate::f2::storage::l0::ops::stage::stage_exports::sift_stage_has_pending,
    sift_stage_host_dropped:
        crate::f2::storage::l0::ops::stage::stage_exports::sift_stage_host_dropped,
    sift_stage_host_staged: crate::f2::storage::l0::ops::stage::api::sift_stage_host_staged,
    sift_stage_peek: crate::f2::storage::l0::ops::stage::stage_exports::sift_stage_peek,
    sift_stage_rows: crate::f2::storage::l0::ops::stage::stage_exports::sift_stage_rows,
    sift_stage_set_bulk: crate::f2::storage::l0::ops::stage::stage_exports::sift_stage_set_bulk,
    st_dels: crate::f2::storage::l0::ops::st_dels,
};
