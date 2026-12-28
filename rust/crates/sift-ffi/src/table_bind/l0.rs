use sift_pg_table::host::L0Host;
pub(super) static TABLE: L0Host = L0Host {
    #[cfg(feature = "host-pg")]
    sift_cache_adopt_in_raw: crate::f2::storage::l0::gbuf::sift_cache_adopt_in_raw,
    #[cfg(feature = "host-pg")]
    sift_del_bulk: crate::f2::storage::l0::del::sift_del_bulk,
    #[cfg(feature = "host-pg")]
    sift_del_route: crate::f2::storage::l0::del::route_slab::sift_del_route,
    #[cfg(feature = "host-pg")]
    sift_del_route_finish: crate::f2::storage::l0::del::route_slab::sift_del_route_finish,
    #[cfg(feature = "host-pg")]
    sift_dv_consolidate: crate::f2::storage::l0::delvec::api::sift_dv_consolidate,
    #[cfg(feature = "host-pg")]
    sift_dv_find: crate::f2::storage::l0::delvec::dv_exports::sift_dv_find,
    #[cfg(feature = "host-pg")]
    sift_dv_mask64: crate::f2::storage::l0::delvec::api::sift_dv_mask64,
    #[cfg(feature = "host-pg")]
    sift_dv_settle_due: crate::f2::storage::l0::delvec::dv_exports::sift_dv_settle_due,
    #[cfg(feature = "host-pg")]
    sift_dv_settle_part: crate::f2::storage::l0::delvec::api::sift_dv_settle_part,
    #[cfg(feature = "host-pg")]
    sift_f2_gbuf_bytes: crate::f2::storage::l0::gbuf::gbuf::sift_f2_gbuf_bytes,
    #[cfg(feature = "host-pg")]
    sift_f2_gbuf_load_maint: crate::f2::storage::l0::gbuf::slice::sift_f2_gbuf_load_maint,
    #[cfg(feature = "host-pg")]
    sift_f2_gbuf_ref: crate::f2::storage::l0::gbuf::gbuf::sift_f2_gbuf_ref,
    #[cfg(feature = "host-pg")]
    sift_f2_gbuf_row_of: crate::f2::storage::l0::gbuf::gbuf::sift_f2_gbuf_row_of,
    #[cfg(feature = "host-pg")]
    sift_f2_gbuf_unref: crate::f2::storage::l0::gbuf::gbuf::sift_f2_gbuf_unref,
    #[cfg(feature = "host-pg")]
    sift_f2_pin_cache_off: crate::f2::storage::l0::gbuf::pin_cache::sift_f2_pin_cache_off,
    #[cfg(feature = "host-pg")]
    sift_l0_dir_pages: crate::f2::storage::l0::ops::l0_api::sift_l0_dir_pages,
    #[cfg(feature = "host-pg")]
    sift_l0_lock_range: crate::f2::storage::l0::ops::l0_api::sift_l0_lock_range,
    #[cfg(feature = "host-pg")]
    sift_l0_slab_flush: crate::f2::storage::l0::ops::l0_api::sift_l0_slab_flush,
    #[cfg(feature = "host-pg")]
    sift_l0_slab_is_dir: crate::f2::storage::l0::ops::l0_api::sift_l0_slab_is_dir,
    #[cfg(feature = "host-pg")]
    sift_l0_slab_rows: crate::f2::storage::l0::ops::slab::sift_l0_slab_rows,
    #[cfg(feature = "host-pg")]
    sift_part_spec_stamp: crate::f2::storage::l0::ops::stage::stage_exports::sift_part_spec_stamp,
    #[cfg(feature = "host-pg")]
    sift_pdel_idx_free: |px| unsafe {
        crate::f2::storage::l0::del::pend::stamp::sift_pdel_idx_free(px.cast())
    },
    #[cfg(feature = "host-pg")]
    sift_pend_del_stamp: crate::f2::storage::l0::del::sift_pend_del_stamp,
    #[cfg(feature = "host-pg")]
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
    #[cfg(feature = "host-pg")]
    sift_r3_dv_refresh_desc:
        crate::f2::storage::l0::delvec::dv_delta_exports::sift_r3_dv_refresh_desc,
    #[cfg(feature = "host-pg")]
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
    #[cfg(feature = "host-pg")]
    sift_r3_gbuf_decode: crate::f2::storage::l0::gbuf::gbuf::sift_r3_gbuf_decode,
    #[cfg(feature = "host-pg")]
    sift_r3_gbuf_tids: crate::f2::storage::l0::gbuf::gbuf::sift_r3_gbuf_tids,
    #[cfg(feature = "host-pg")]
    sift_r3_l0_pace_pay_try: crate::f2::storage::l0::ops::pg::l0::sift_r3_l0_pace_pay_try,
    #[cfg(feature = "host-pg")]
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
    #[cfg(feature = "host-pg")]
    sift_r3_pdel_idx_build: |tids, n, out| unsafe {
        crate::f2::storage::l0::del::pend::stamp::sift_r3_pdel_idx_build(tids, n, out.cast())
    },
    #[cfg(feature = "host-pg")]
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
    #[cfg(feature = "host-pg")]
    sift_r3_pin_dv_granule: crate::f2::storage::l0::gbuf::dv::sift_r3_pin_dv_granule,
    #[cfg(feature = "host-pg")]
    sift_r3_pin_granule_tids: crate::f2::storage::l0::gbuf::gbuf::sift_r3_pin_granule_tids,
    #[cfg(feature = "host-pg")]
    sift_r3_pin_open: crate::f2::storage::l0::gbuf::pin_cache::sift_r3_pin_open,
    #[cfg(feature = "host-pg")]
    sift_r3_pin_tidx: crate::f2::storage::l0::gbuf::gbuf::sift_r3_pin_tidx,
    #[cfg(feature = "host-pg")]
    sift_r3_rb_ctx_delete: crate::f2::storage::l0::rowbuf::sift_r3_rb_ctx_delete,
    #[cfg(feature = "host-pg")]
    sift_r3_rb_ctx_reset: crate::f2::storage::l0::rowbuf::sift_r3_rb_ctx_reset,
    #[cfg(feature = "host-pg")]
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
    #[cfg(feature = "host-pg")]
    sift_r3_rowbuf_new_named: |spec, name, out, err| unsafe {
        crate::f2::storage::l0::rowbuf::buf_granule::sift_r3_rowbuf_new_named(
            spec.cast(),
            name,
            out,
            err,
        )
    },
    #[cfg(feature = "host-pg")]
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
    #[cfg(feature = "host-pg")]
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
    #[cfg(feature = "host-pg")]
    sift_r3_stage_cancel_tid:
        crate::f2::storage::l0::ops::stage::stage_exports::tail::sift_r3_stage_cancel_tid,
    #[cfg(feature = "host-pg")]
    sift_r3_stage_delete:
        crate::f2::storage::l0::ops::stage::stage_exports::tail::sift_r3_stage_delete,
    #[cfg(feature = "host-pg")]
    sift_r3_stage_delete_spec_abort:
        crate::f2::storage::l0::ops::stage::stage_exports::tail::sift_r3_stage_delete_spec_abort,
    #[cfg(feature = "host-pg")]
    sift_r3_stage_delete_update:
        crate::f2::storage::l0::ops::stage::stage_exports::tail::sift_r3_stage_delete_update,
    #[cfg(feature = "host-pg")]
    sift_r3_stage_discard: crate::f2::storage::l0::ops::stage::stage_exports::sift_r3_stage_discard,
    #[cfg(feature = "host-pg")]
    sift_r3_stage_find_insert:
        crate::f2::storage::l0::ops::stage::stage_exports::tail::sift_r3_stage_find_insert,
    #[cfg(feature = "host-pg")]
    sift_r3_stage_flush:
        crate::f2::storage::l0::ops::stage::stage_exports::tail::sift_r3_stage_flush,
    #[cfg(feature = "host-pg")]
    sift_r3_stage_flush_host_pending:
        crate::f2::storage::l0::ops::stage::stage_exports::tail::sift_r3_stage_flush_host_pending,
    #[cfg(feature = "host-pg")]
    sift_r3_stage_flush_with_deletes:
        crate::f2::storage::l0::ops::stage::stage_exports::tail::sift_r3_stage_flush_with_deletes,
    #[cfg(feature = "host-pg")]
    sift_r3_stage_get: crate::f2::storage::l0::ops::stage::stage_exports::sift_r3_stage_get,
    #[cfg(feature = "host-pg")]
    sift_r3_stage_holds_in:
        crate::f2::storage::l0::ops::stage::stage_exports::tail::sift_r3_stage_holds_in,
    #[cfg(feature = "host-pg")]
    sift_r3_stage_note_uncommitted_layout:
        crate::f2::storage::l0::ops::stage::flush::sift_r3_stage_note_uncommitted_layout,
    #[cfg(feature = "host-pg")]
    sift_r3_stage_rows_among:
        crate::f2::storage::l0::ops::stage::stage_exports::tail::sift_r3_stage_rows_among,
    #[cfg(feature = "host-pg")]
    sift_rowbuf_free: crate::f2::storage::l0::rowbuf::buf_granule::sift_rowbuf_free,
    #[cfg(feature = "host-pg")]
    sift_rowbuf_set_tid: crate::f2::storage::l0::rowbuf::buf_granule::sift_rowbuf_set_tid,
    #[cfg(feature = "host-pg")]
    sift_stage_bulk_budget:
        crate::f2::storage::l0::ops::stage::stage_exports::sift_stage_bulk_budget,
    #[cfg(feature = "host-pg")]
    sift_stage_conflict_in: crate::f2::storage::l0::ops::stage::api::sift_stage_conflict_in,
    #[cfg(feature = "host-pg")]
    sift_stage_delete_sub: crate::f2::storage::l0::ops::stage::del::sift_stage_delete_sub,
    #[cfg(feature = "host-pg")]
    sift_stage_find_delete: crate::f2::storage::l0::ops::stage::del::sift_stage_find_delete,
    #[cfg(feature = "host-pg")]
    sift_stage_has_pending:
        crate::f2::storage::l0::ops::stage::stage_exports::sift_stage_has_pending,
    #[cfg(feature = "host-pg")]
    sift_stage_host_dropped:
        crate::f2::storage::l0::ops::stage::stage_exports::sift_stage_host_dropped,
    #[cfg(feature = "host-pg")]
    sift_stage_host_staged: crate::f2::storage::l0::ops::stage::api::sift_stage_host_staged,
    #[cfg(feature = "host-pg")]
    sift_stage_peek: crate::f2::storage::l0::ops::stage::stage_exports::sift_stage_peek,
    #[cfg(feature = "host-pg")]
    sift_stage_rows: crate::f2::storage::l0::ops::stage::stage_exports::sift_stage_rows,
    #[cfg(feature = "host-pg")]
    sift_stage_set_bulk: crate::f2::storage::l0::ops::stage::stage_exports::sift_stage_set_bulk,
    #[cfg(feature = "host-pg")]
    st_dels: crate::f2::storage::l0::ops::st_dels,
};
