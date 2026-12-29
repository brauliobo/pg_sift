use sift_pg_table::host::StorageHost;
pub(super) static TABLE: StorageHost = StorageHost {
    pg_free: crate::f2::storage::abi::base::pg_free,
    pg_mcxt_delete: crate::f2::storage::common::pg_mcxt_delete,
    pg_mcxt_reset: crate::f2::storage::common::pg_mcxt_reset,
    sift_cd_pg_delta_changes: crate::f2::storage::col_delta::pg_leaves::sift_cd_pg_delta_changes,
    sift_cdi_fallback: crate::f2::storage::col_delta::host_fb::sift_cdi_fallback,
    sift_cdi_locate_published: |index, store, a2, tid, loc, tail, range| unsafe {
        crate::f2::storage::col_delta::srv_stage::sift_cdi_locate_published(
            index,
            store,
            a2,
            tid,
            loc,
            tail,
            range.cast(),
        )
    },
    sift_defaults_add: crate::f2::storage::meta::defaults::sift_defaults_add,
    sift_defaults_add_dropped: crate::f2::storage::meta::defaults::sift_defaults_add_dropped,
    sift_defaults_check: crate::f2::storage::meta::defaults::sift_defaults_check,
    sift_defaults_decode: crate::f2::storage::meta::defaults::sift_defaults_decode,
    sift_defaults_encode: crate::f2::storage::meta::defaults::sift_defaults_encode,
    sift_defaults_free: crate::f2::storage::meta::defaults::sift_defaults_free,
    sift_defaults_new: crate::f2::storage::meta::defaults::sift_defaults_new,
    sift_defaults_status_text: crate::f2::storage::meta::defaults::sift_defaults_status_text,
    sift_f2_exc_blocks_pred: |rel, pin, part, def, p, exc, nexc, g, leaf| unsafe {
        crate::f2::storage::part::pin_scan::sift_f2_exc_blocks_pred(
            crate::f2::storage::part::pin_scan::SiftF2ExcBlocksPredArgs {
                rel,
                pin,
                part,
                def,
                pred: p,
                ex: exc,
                nex: nexc,
                g,
                col: leaf,
            },
        )
    },
    sift_f2_forget_file: crate::f2::storage::build::core::build::exports::sift_f2_forget_file,
    sift_f2_granule_spans: |p_0, p_1, p_2, p_3, p_4, p_5, p_6| unsafe {
        crate::f2::storage::part::prune::ext::sift_f2_granule_spans(
            p_0,
            p_1,
            p_2,
            p_3,
            p_4.cast(),
            p_5.cast(),
            p_6,
        )
    },
    sift_f2_key_plan: crate::f2::storage::part::marks::sift_f2_key_plan,
    sift_f2_key_set: crate::f2::storage::part::prune::sift_f2_key_set,
    sift_f2_l0_bounds_wanted: crate::f2::storage::part::prune::ext::sift_f2_l0_bounds_wanted,
    sift_f2_part_overlaps: crate::f2::storage::part::prune::sift_f2_part_overlaps,
    sift_f2_rel_invalidate: crate::f2::storage::store::sift_f2_rel_invalidate,
    sift_f2_store_cached: crate::f2::storage::store::sift_f2_store_cached,
    sift_f2_store_cut: crate::f2::storage::part::prune::ext::sift_f2_store_cut,
    sift_f2_store_morsel_stream: |s, lookup, arg| unsafe {
        crate::f2::storage::store::scan::sift_f2_store_morsel_stream(s.cast(), lookup, arg)
    },
    sift_f2_store_pack_row: |rel,
                             store,
                             row_cx,
                             tid,
                             values,
                             isnull,
                             spill_wide_blobs,
                             cells,
                             elem,
                             key| unsafe {
        crate::f2::storage::store::sift_f2_store_pack_row(
            crate::f2::storage::store::SiftF2StorePackRowArgs {
                rel,
                store,
                row_cx,
                tid,
                values,
                isnull,
                spill_wide_blobs,
                cells,
                elem,
                key,
            },
        )
    },
    sift_f2_store_rel: crate::f2::storage::part::marks::sift_f2_store_rel,
    sift_f2_store_scan_close: |s| unsafe {
        crate::f2::storage::store::scan::sift_f2_store_scan_close(s.cast())
    },
    sift_f2_store_scan_morsel: |s, refp, first, n, sink, arg| unsafe {
        crate::f2::storage::store::scan::sift_f2_store_scan_morsel(
            s.cast(),
            refp.cast(),
            first,
            n,
            sink,
            arg,
        )
    },
    sift_f2_store_scan_open: |o| unsafe {
        crate::f2::storage::store::scan::sift_f2_store_scan_open(o).cast()
    },
    sift_f2_store_zones_exclude: crate::f2::storage::store::scan::sift_f2_store_zones_exclude,
    sift_f2_tier_maintain: crate::f2::storage::tier::step_run::sift_f2_tier_maintain,
    sift_f2_time_window: crate::f2::storage::part::prune::ext::sift_f2_time_window,
    sift_f2_validation_heap_blocks:
        crate::f2::storage::build::core::validate::sift_f2_validation_heap_blocks,
    sift_f2d_pdel_idx_has: crate::f2::storage::build::hooks_c::sift_f2d_pdel_idx_has,
    sift_f2d_read_next_fxid: crate::f2::storage::build::hooks::sift_f2d_read_next_fxid,
    sift_granule_state_digest_col_patch:
        crate::f2::storage::part::granule_state::sift_granule_state_digest_col_patch,
    sift_granule_state_digest_finish:
        crate::f2::storage::part::granule_state::sift_granule_state_digest_finish,
    sift_part_open: crate::f2::storage::part::base::format::format_exports::tail::sift_part_open,
    sift_part_read_section: crate::f2::storage::part::base::api::sift_part_read_section,
    sift_part_section: crate::f2::storage::part::base::read::sift_part_section,
    sift_r3_f2_validate_concurrent: |heap, index, info, snapshot, state, build, out_blocks, err| unsafe {
        crate::f2::storage::build::core::validate::sift_r3_f2_validate_concurrent(
            crate::f2::storage::build::core::validate::SiftR3F2ValidateConcurrentArgs {
                heap,
                index,
                info,
                snapshot,
                state: state.cast(),
                build: build.cast(),
                out_blocks,
                err,
            },
        )
    },
    sift_r3_f2_validation_capture: |scan, ctx, out, err| unsafe {
        crate::f2::storage::build::core::validate::sift_r3_f2_validation_capture(
            scan.cast(),
            ctx,
            out.cast(),
            err,
        )
    },
    sift_r3_mcxt_current: crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current,
    sift_r3_mcxt_switch: crate::f2::storage::abi::granule_gp::sift_r3_mcxt_switch,
    sift_r3_part_open:
        crate::f2::storage::part::base::format::format_exports::tail::sift_r3_part_open,
    sift_r3_part_open_desc:
        crate::f2::storage::part::base::format::format_exports::tail::sift_r3_part_open_desc,
    sift_r3_part_read_section: crate::f2::storage::part::base::read::sift_r3_part_read_section,
    sift_r3_part_read_section_bytes:
        crate::f2::storage::part::base::read::sift_r3_part_read_section_bytes,
    exc_payload_one: crate::f2::storage::granule::core::exc_payload_one,
    sift_rs_granule_frame_f8: crate::f2::storage::granule::codes::sift_rs_granule_frame_f8,
    sift_rs_granule_frame_ref: |v, col, row, ref_out, framed_out| unsafe {
        crate::f2::storage::granule::codes::sift_rs_granule_frame_ref(
            v,
            col,
            row,
            ref_out.cast(),
            framed_out,
        )
    },
    sift_rs_granule_frame_str: crate::f2::storage::granule::codes::sift_rs_granule_frame_str,
    sift_tier_pf_close: |pf| unsafe {
        crate::f2::storage::tier::prefetch::sift_tier_pf_close(pf.cast())
    },
    sift_tier_pf_table_step: |rel,
                              pin,
                              g,
                              owner_cx,
                              pf_slot,
                              next_g,
                              cb_armed,
                              wanted,
                              wanted_arg| {
        unsafe {
            crate::f2::storage::tier::remote_api::sift_tier_pf_table_step(
                crate::f2::storage::tier::remote_api::SiftTierPfTableStepArgs {
                    rel,
                    pin,
                    g,
                    owner_cx,
                    pf_slot: pf_slot.cast(),
                    next_g,
                    cb_armed,
                    wanted,
                    wanted_arg,
                },
            )
        }
    },
    sift_ttl_policy_of: crate::f2::storage::tier::policy::sift_ttl_policy_of,
    sift_ttl_rearm_rocompat: crate::f2::storage::tier::policy::sql::sift_ttl_rearm_rocompat,
    sift_vis_deleted: crate::f2::storage::part::vis::sift_vis_deleted,
    sift_vis_part_inserts_settled: crate::f2::storage::part::vis::sift_vis_part_inserts_settled,
    sift_vis_snap_xmin: crate::f2::storage::part::vis::sift_vis_snap_xmin,
    store_open_impl: crate::f2::storage::store::store_open_impl,
};
