use sift_pg_table::host::RootHost;
pub(super) static TABLE: RootHost = RootHost {
    #[cfg(feature = "host-pg")]
    locate_checked_packed_res: |rel, store, tid, check, arg, packed, loc, version| unsafe {
        crate::f2::storage::root::scan::locate::locate_checked_packed_res(
            crate::f2::storage::root::scan::locate::LocateCheckedPackedResArgs {
                rel,
                store,
                tid,
                check,
                arg,
                packed,
                loc,
                version,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_f2_locate_published_if: |rel, store, tid, live_only, range, accept, remap, arg, loc| unsafe {
        crate::f2::storage::root::scan::locate::sift_f2_locate_published_if(
            crate::f2::storage::root::scan::locate::SiftF2LocatePublishedIfArgs {
                rel,
                store,
                tid,
                live_only,
                range,
                accept,
                remap,
                arg,
                loc,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    partentry_disk_tail_blk: crate::f2::storage::root::tail::prims::partentry_disk_tail_blk,
    #[cfg(feature = "host-pg")]
    sift_batch_flush_rows: crate::f2::storage::root::entry::sift_batch_flush_rows,
    #[cfg(feature = "host-pg")]
    sift_batch_route: crate::f2::storage::root::entry::sift_batch_route,
    #[cfg(feature = "host-pg")]
    sift_batch_row_bytes: crate::f2::storage::root::entry::sift_batch_row_bytes,
    #[cfg(feature = "host-pg")]
    sift_batch_vblocks: crate::f2::storage::root::entry::sift_batch_vblocks,
    #[cfg(feature = "host-pg")]
    sift_f2_def_hint: crate::f2::storage::root::rel::rel::sift_f2_def_hint,
    #[cfg(feature = "host-pg")]
    sift_f2_def_kind: crate::f2::storage::root::rel::rel::sift_f2_def_kind,
    #[cfg(feature = "host-pg")]
    sift_f2_def_map_key: crate::f2::storage::root::rel::rel::sift_f2_def_map_key,
    #[cfg(feature = "host-pg")]
    sift_f2_def_top_key: crate::f2::storage::root::rel::rel::sift_f2_def_top_key,
    #[cfg(feature = "host-pg")]
    sift_f2_gbuf_hold: crate::f2::storage::root::stor::gbuf::sift_f2_gbuf_hold,
    #[cfg(feature = "host-pg")]
    sift_f2_gbuf_track_xact: crate::f2::storage::root::stor::gbuf::sift_f2_gbuf_track_xact,
    #[cfg(feature = "host-pg")]
    sift_f2_gbuf_unhold: crate::f2::storage::root::stor::gbuf::sift_f2_gbuf_unhold,
    #[cfg(feature = "host-pg")]
    sift_f2_gbuf_untrack_xact: crate::f2::storage::root::stor::gbuf::sift_f2_gbuf_untrack_xact,
    #[cfg(feature = "host-pg")]
    sift_f2_locate_checked: crate::f2::storage::root::scan::locate::sift_f2_locate_checked,
    #[cfg(feature = "host-pg")]
    sift_f2_locate_order: crate::f2::storage::root::scan::locate_ops::sift_f2_locate_order,
    #[cfg(feature = "host-pg")]
    sift_f2_manifest_meta: crate::f2::storage::root::cache::sift_f2_manifest_meta,
    #[cfg(feature = "host-pg")]
    sift_f2_par_plan_stream: crate::f2::storage::root::scan::par::sift_f2_par_plan_stream,
    #[cfg(feature = "host-pg")]
    sift_f2_parallel_view: crate::f2::storage::root::scan::slab_view::sift_f2_parallel_view,
    #[cfg(feature = "host-pg")]
    sift_f2_pg_check_interrupts_try:
        crate::f2::storage::root::pg_prims::sift_f2_pg_check_interrupts_try,
    #[cfg(feature = "host-pg")]
    sift_f2_pin_exc: crate::f2::storage::root::trampolines::sift_f2_pin_exc,
    #[cfg(feature = "host-pg")]
    sift_f2_pin_hold_ref: crate::f2::storage::root::stor::gbuf::sift_f2_pin_hold_ref,
    #[cfg(feature = "host-pg")]
    sift_f2_pin_unhold: crate::f2::storage::root::stor::gbuf::sift_f2_pin_unhold,
    #[cfg(feature = "host-pg")]
    sift_f2_pin_zones: crate::f2::storage::root::trampolines::sift_f2_pin_zones,
    #[cfg(feature = "host-pg")]
    sift_f2_scan_morsel: crate::f2::storage::root::scan::par::sift_f2_scan_morsel,
    #[cfg(feature = "host-pg")]
    sift_f2_scan_morsel_begin: crate::f2::storage::root::scan::par::sift_f2_scan_morsel_begin,
    #[cfg(feature = "host-pg")]
    sift_f2_slab_desc_read: crate::f2::storage::root::scan::slab_view::sift_f2_slab_desc_read,
    #[cfg(feature = "host-pg")]
    sift_f2_spec_key_sig: crate::f2::storage::root::entry::sift_f2_spec_key_sig,
    #[cfg(feature = "host-pg")]
    sift_f2_tail_relocate_ex: |rel,
                               store,
                               horizon,
                               _hot_cut,
                               skip_scope,
                               keep_dead,
                               skip_gen_from,
                               lock_skipped| unsafe {
        crate::f2::storage::root::tail::sift_f2_tail_relocate_ex(
            crate::f2::storage::root::tail::SiftF2TailRelocateExArgs {
                rel,
                store,
                horizon,
                _hot_cut,
                skip_scope,
                keep_dead,
                skip_gen_from,
                lock_skipped,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_f2_tid_scan_view: crate::f2::storage::root::scan::locate_ops::sift_f2_tid_scan_view,
    #[cfg(feature = "host-pg")]
    sift_f2s3_chk_mcxt_create_try:
        crate::f2::storage::root::check::prims::sift_f2s3_chk_mcxt_create_try,
    #[cfg(feature = "host-pg")]
    sift_f2s3_jrnl_check_drop_nn_try:
        crate::f2::storage::root::journal::host::sift_f2s3_jrnl_check_drop_nn_try,
    #[cfg(feature = "host-pg")]
    sift_part_try_seal: crate::f2::storage::root::trampolines::sift_part_try_seal,
    #[cfg(feature = "host-pg")]
    sift_plan_cache_get: crate::f2::storage::root::cache::sift_plan_cache_get,
    #[cfg(feature = "host-pg")]
    sift_skip_open: |rel, part| unsafe {
        crate::f2::storage::root::trampolines::sift_skip_open(rel, part).cast()
    },
    #[cfg(feature = "host-pg")]
    sift_skip_probe: |rel, part, r, q, g, no_nulls| unsafe {
        crate::f2::storage::root::trampolines::sift_skip_probe(
            rel,
            part,
            r.cast(),
            q.cast(),
            g,
            no_nulls,
        )
    },
    #[cfg(feature = "host-pg")]
    sift_skip_query: |r, def, p, dict, ps| unsafe {
        crate::f2::storage::root::trampolines::sift_skip_query(r.cast(), def, p, dict.cast(), ps)
            .cast()
    },
    #[cfg(feature = "host-pg")]
    sift_tid_hash_probe: |rel, part, dir, nrows, tid, probe, match_fn, arg| unsafe {
        crate::f2::storage::root::trampolines::sift_tid_hash_probe(
            crate::f2::storage::root::trampolines::SiftTidHashProbeArgs {
                rel,
                part,
                dir,
                nrows,
                tid,
                probe: probe.cast(),
                match_fn,
                arg,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    tid_scan_open_res: crate::f2::storage::root::scan::locate_ops::tid_scan_open_res,
    #[cfg(feature = "host-pg")]
    tid_scan_visit_res: crate::f2::storage::root::scan::locate_ops::tid_scan_visit_res,
    #[cfg(feature = "host-pg")]
    view_matching_res: crate::f2::storage::root::scan::slab_view::view_matching_res,
    #[cfg(feature = "host-pg")]
    visit_granules_res: crate::f2::storage::root::scan::locate_ops::visit_granules_res,
};
