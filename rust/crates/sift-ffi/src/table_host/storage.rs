use sift_pg_table::host::StorageHost;

pub(super) static TABLE: StorageHost = StorageHost {
    #[cfg(feature = "host-pg")]
    pg_free: crate::f2::storage::abi::base::pg_free,
    #[cfg(feature = "host-pg")]
    pg_mcxt_delete: crate::f2::storage::common::pg_mcxt_delete,
    #[cfg(feature = "host-pg")]
    pg_mcxt_reset: crate::f2::storage::common::pg_mcxt_reset,
    #[cfg(feature = "host-pg")]
    sift_cd_pg_delta_changes: crate::f2::storage::col_delta::pg_leaves::sift_cd_pg_delta_changes,
    #[cfg(feature = "host-pg")]
    sift_cdi_fallback: crate::f2::storage::col_delta::host_fb::sift_cdi_fallback,
    #[cfg(feature = "host-pg")]
    sift_cdi_locate_published: |index, store, a2, tid, loc, tail, range| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe {
            crate::f2::storage::col_delta::srv_stage::sift_cdi_locate_published(
                index,
                store,
                a2,
                tid,
                loc,
                tail,
                range.cast(),
            )
        }
    },
    #[cfg(feature = "host-pg")]
    sift_defaults_add: crate::f2::storage::meta::defaults::sift_defaults_add,
    #[cfg(feature = "host-pg")]
    sift_defaults_add_dropped: crate::f2::storage::meta::defaults::sift_defaults_add_dropped,
    #[cfg(feature = "host-pg")]
    sift_defaults_check: crate::f2::storage::meta::defaults::sift_defaults_check,
    #[cfg(feature = "host-pg")]
    sift_defaults_decode: crate::f2::storage::meta::defaults::sift_defaults_decode,
    #[cfg(feature = "host-pg")]
    sift_defaults_encode: crate::f2::storage::meta::defaults::sift_defaults_encode,
    #[cfg(feature = "host-pg")]
    sift_defaults_free: crate::f2::storage::meta::defaults::sift_defaults_free,
    #[cfg(feature = "host-pg")]
    sift_defaults_new: crate::f2::storage::meta::defaults::sift_defaults_new,
    #[cfg(feature = "host-pg")]
    sift_defaults_status_text: crate::f2::storage::meta::defaults::sift_defaults_status_text,
    #[cfg(feature = "host-pg")]
    sift_f2_exc_blocks_pred: crate::f2::storage::part::pin_scan::sift_f2_exc_blocks_pred,
    #[cfg(feature = "host-pg")]
    sift_f2_forget_file: crate::f2::storage::build::core::build::build_exports::sift_f2_forget_file,
    #[cfg(feature = "host-pg")]
    sift_f2_granule_spans: |p_0, p_1, p_2, p_3, p_4, p_5, p_6| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe {
            crate::f2::storage::part::prune::ext::sift_f2_granule_spans(
                p_0,
                p_1,
                p_2,
                p_3,
                p_4,
                p_5.cast(),
                p_6,
            )
        }
    },
    #[cfg(feature = "host-pg")]
    sift_f2_key_plan: crate::f2::storage::part::marks::sift_f2_key_plan,
    #[cfg(feature = "host-pg")]
    sift_f2_key_set: crate::f2::storage::part::prune::sift_f2_key_set,
    #[cfg(feature = "host-pg")]
    sift_f2_l0_bounds_wanted: crate::f2::storage::part::prune::ext::sift_f2_l0_bounds_wanted,
    #[cfg(feature = "host-pg")]
    sift_f2_part_overlaps: crate::f2::storage::part::prune::sift_f2_part_overlaps,
    #[cfg(feature = "host-pg")]
    sift_f2_rel_invalidate: crate::f2::storage::store::sift_f2_rel_invalidate,
    #[cfg(feature = "host-pg")]
    sift_f2_store_cached: crate::f2::storage::store::sift_f2_store_cached,
    #[cfg(feature = "host-pg")]
    sift_f2_store_cut: crate::f2::storage::part::prune::ext::sift_f2_store_cut,
    #[cfg(feature = "host-pg")]
    sift_f2_store_morsel_stream: |s, lookup, arg| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe {
            crate::f2::storage::store::scan::sift_f2_store_morsel_stream(s.cast(), lookup, arg)
        }
    },
    #[cfg(feature = "host-pg")]
    sift_f2_store_pack_row: crate::f2::storage::store::sift_f2_store_pack_row,
    #[cfg(feature = "host-pg")]
    sift_f2_store_rel: crate::f2::storage::part::marks::sift_f2_store_rel,
    #[cfg(feature = "host-pg")]
    sift_f2_store_scan_close: |s| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe { crate::f2::storage::store::scan::sift_f2_store_scan_close(s.cast()) }
    },
    #[cfg(feature = "host-pg")]
    sift_f2_store_scan_morsel: |s, refp, first, n, sink, arg| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe {
            crate::f2::storage::store::scan::sift_f2_store_scan_morsel(
                s.cast(),
                refp.cast(),
                first,
                n,
                sink,
                arg,
            )
        }
    },
    #[cfg(feature = "host-pg")]
    sift_f2_store_scan_open: |o| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe { crate::f2::storage::store::scan::sift_f2_store_scan_open(o).cast() }
    },
    #[cfg(feature = "host-pg")]
    sift_f2_store_zones_exclude: crate::f2::storage::store::scan::sift_f2_store_zones_exclude,
    #[cfg(feature = "host-pg")]
    sift_f2_tier_maintain: crate::f2::storage::tier::step_run::sift_f2_tier_maintain,
    #[cfg(feature = "host-pg")]
    sift_f2_time_window: crate::f2::storage::part::prune::ext::sift_f2_time_window,
    #[cfg(feature = "host-pg")]
    sift_f2_validation_heap_blocks:
        crate::f2::storage::build::core::validate::sift_f2_validation_heap_blocks,
    #[cfg(feature = "host-pg")]
    sift_f2d_pdel_idx_has: crate::f2::storage::build::hooks_c::sift_f2d_pdel_idx_has,
    #[cfg(feature = "host-pg")]
    sift_f2d_read_next_fxid: crate::f2::storage::build::hooks::sift_f2d_read_next_fxid,
    #[cfg(feature = "host-pg")]
    sift_granule_state_digest_col_patch:
        crate::f2::storage::part::granule_state::sift_granule_state_digest_col_patch,
    #[cfg(feature = "host-pg")]
    sift_granule_state_digest_finish:
        crate::f2::storage::part::granule_state::sift_granule_state_digest_finish,
    #[cfg(feature = "host-pg")]
    sift_part_open: crate::f2::storage::part::base::format::format_exports::tail::sift_part_open,
    #[cfg(feature = "host-pg")]
    sift_part_read_section: crate::f2::storage::part::base::api::sift_part_read_section,
    #[cfg(feature = "host-pg")]
    sift_part_section: crate::f2::storage::part::base::read::sift_part_section,
    #[cfg(feature = "host-pg")]
    sift_r3_f2_validate_concurrent: |heap, index, info, snapshot, state, build, out_blocks, err| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe {
            crate::f2::storage::build::core::validate::sift_r3_f2_validate_concurrent(
                heap,
                index,
                info,
                snapshot,
                state.cast(),
                build.cast(),
                out_blocks,
                err,
            )
        }
    },
    #[cfg(feature = "host-pg")]
    sift_r3_f2_validation_capture: |scan, ctx, out, err| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe {
            crate::f2::storage::build::core::validate::sift_r3_f2_validation_capture(
                scan,
                ctx,
                out.cast(),
                err,
            )
        }
    },
    #[cfg(feature = "host-pg")]
    sift_r3_mcxt_current: crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current,
    #[cfg(feature = "host-pg")]
    sift_r3_mcxt_switch: crate::f2::storage::abi::granule_gp::sift_r3_mcxt_switch,
    #[cfg(feature = "host-pg")]
    sift_r3_part_open:
        crate::f2::storage::part::base::format::format_exports::tail::sift_r3_part_open,
    #[cfg(feature = "host-pg")]
    sift_r3_part_open_desc:
        crate::f2::storage::part::base::format::format_exports::tail::sift_r3_part_open_desc,
    #[cfg(feature = "host-pg")]
    sift_r3_part_read_section: crate::f2::storage::part::base::read::sift_r3_part_read_section,
    #[cfg(feature = "host-pg")]
    sift_r3_part_read_section_bytes:
        crate::f2::storage::part::base::read::sift_r3_part_read_section_bytes,
    #[cfg(feature = "host-pg")]
    sift_rs_granule_exc_payload_in: |v, col, row, er, len_out, pay_out, err| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe {
            crate::f2::storage::granule::core::ext::sift_rs_granule_exc_payload_in(
                v,
                col,
                row,
                er.cast(),
                len_out,
                pay_out,
                err,
            )
        }
    },
    #[cfg(feature = "host-pg")]
    sift_rs_granule_frame_f8: crate::f2::storage::granule::codes::sift_rs_granule_frame_f8,
    #[cfg(feature = "host-pg")]
    sift_rs_granule_frame_ref: |v, col, row, ref_out, framed_out, err| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe {
            crate::f2::storage::granule::codes::sift_rs_granule_frame_ref(
                v,
                col,
                row,
                ref_out.cast(),
                framed_out,
                err,
            )
        }
    },
    #[cfg(feature = "host-pg")]
    sift_rs_granule_frame_str: crate::f2::storage::granule::codes::sift_rs_granule_frame_str,
    #[cfg(feature = "host-pg")]
    sift_tier_pf_close: |pf| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe { crate::f2::storage::tier::prefetch::sift_tier_pf_close(pf.cast()) }
    },
    #[cfg(feature = "host-pg")]
    sift_tier_pf_table_step: |rel,
                              pin,
                              g,
                              owner_cx,
                              pf_slot,
                              next_g,
                              cb_armed,
                              wanted,
                              wanted_arg| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe {
            crate::f2::storage::tier::remote_api::sift_tier_pf_table_step(
                rel,
                pin,
                g,
                owner_cx,
                pf_slot.cast(),
                next_g,
                cb_armed,
                wanted,
                wanted_arg,
            )
        }
    },
    #[cfg(feature = "host-pg")]
    sift_ttl_policy_of: crate::f2::storage::tier::policy::sift_ttl_policy_of,
    #[cfg(feature = "host-pg")]
    sift_ttl_rearm_rocompat: crate::f2::storage::tier::policy::sql::sift_ttl_rearm_rocompat,
    #[cfg(feature = "host-pg")]
    sift_vis_deleted: crate::f2::storage::part::vis::sift_vis_deleted,
    #[cfg(feature = "host-pg")]
    sift_vis_part_inserts_settled: crate::f2::storage::part::vis::sift_vis_part_inserts_settled,
    #[cfg(feature = "host-pg")]
    sift_vis_snap_xmin: crate::f2::storage::part::vis::sift_vis_snap_xmin,
    #[cfg(feature = "host-pg")]
    store_open_impl: crate::f2::storage::store::store_open_impl,
};
