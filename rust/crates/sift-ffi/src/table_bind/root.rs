use sift_pg_table::host::RootHost;
pub(super) static TABLE: RootHost = RootHost {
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
    partentry_disk_tail_blk: crate::f2::storage::root::tail::prims::partentry_disk_tail_blk,
    sift_batch_flush_rows: crate::f2::storage::root::entry::sift_batch_flush_rows,
    sift_batch_route: crate::f2::storage::root::entry::sift_batch_route,
    sift_batch_row_bytes: crate::f2::storage::root::entry::sift_batch_row_bytes,
    sift_batch_vblocks: crate::f2::storage::root::entry::sift_batch_vblocks,
    sift_f2_def_hint: crate::f2::storage::root::rel::rel::sift_f2_def_hint,
    sift_f2_def_kind: crate::f2::storage::root::rel::rel::sift_f2_def_kind,
    sift_f2_def_map_key: crate::f2::storage::root::rel::rel::sift_f2_def_map_key,
    sift_f2_def_top_key: crate::f2::storage::root::rel::rel::sift_f2_def_top_key,
    sift_f2_gbuf_hold: crate::f2::storage::root::stor::gbuf::sift_f2_gbuf_hold,
    sift_f2_gbuf_track_xact: crate::f2::storage::root::stor::gbuf::sift_f2_gbuf_track_xact,
    sift_f2_gbuf_unhold: crate::f2::storage::root::stor::gbuf::sift_f2_gbuf_unhold,
    sift_f2_gbuf_untrack_xact: crate::f2::storage::root::stor::gbuf::sift_f2_gbuf_untrack_xact,
    sift_f2_locate_checked: crate::f2::storage::root::scan::locate::sift_f2_locate_checked,
    sift_f2_locate_order: crate::f2::storage::root::scan::locate_ops::sift_f2_locate_order,
    sift_f2_manifest_meta: crate::f2::storage::root::cache::sift_f2_manifest_meta,
    sift_f2_par_plan_stream: crate::f2::storage::root::scan::par::sift_f2_par_plan_stream,
    sift_f2_parallel_view: crate::f2::storage::root::scan::slab_view::sift_f2_parallel_view,
    sift_f2_pg_check_interrupts_try:
        crate::f2::storage::root::pg_prims::sift_f2_pg_check_interrupts_try,
    sift_f2_pin_exc: crate::f2::storage::root::trampolines::sift_f2_pin_exc,
    sift_f2_pin_hold_ref: crate::f2::storage::root::stor::gbuf::sift_f2_pin_hold_ref,
    sift_f2_pin_unhold: crate::f2::storage::root::stor::gbuf::sift_f2_pin_unhold,
    sift_f2_pin_zones: crate::f2::storage::root::trampolines::sift_f2_pin_zones,
    sift_f2_scan_morsel: crate::f2::storage::root::scan::par::sift_f2_scan_morsel,
    sift_f2_scan_morsel_begin: crate::f2::storage::root::scan::par::sift_f2_scan_morsel_begin,
    sift_f2_slab_desc_read: crate::f2::storage::root::scan::slab_view::sift_f2_slab_desc_read,
    sift_f2_spec_key_sig: crate::f2::storage::root::entry::sift_f2_spec_key_sig,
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
    sift_f2_tid_scan_view: crate::f2::storage::root::scan::locate_ops::sift_f2_tid_scan_view,
    sift_f2s3_chk_mcxt_create_try:
        crate::f2::storage::root::check::prims::sift_f2s3_chk_mcxt_create_try,
    sift_f2s3_jrnl_check_drop_nn_try:
        crate::f2::storage::root::journal::host::sift_f2s3_jrnl_check_drop_nn_try,
    sift_part_try_seal: crate::f2::storage::root::trampolines::sift_part_try_seal,
    sift_plan_cache_get: crate::f2::storage::root::cache::sift_plan_cache_get,
    sift_skip_open: |rel, part| unsafe {
        crate::f2::storage::root::trampolines::sift_skip_open(rel, part).cast()
    },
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
    sift_skip_query: |r, def, p, dict, ps| unsafe {
        crate::f2::storage::root::trampolines::sift_skip_query(r.cast(), def, p, dict.cast(), ps)
            .cast()
    },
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
    tid_scan_open_res: crate::f2::storage::root::scan::locate_ops::tid_scan_open_res,
    tid_scan_visit_res: crate::f2::storage::root::scan::locate_ops::tid_scan_visit_res,
    view_matching_res: crate::f2::storage::root::scan::slab_view::view_matching_res,
    visit_granules_res: crate::f2::storage::root::scan::locate_ops::visit_granules_res,
};
