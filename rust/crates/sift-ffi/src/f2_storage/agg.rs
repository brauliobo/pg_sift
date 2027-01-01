use sift_pg_f2_storage::host::AggHost;
pub(super) const AGG_HOST: AggHost = AggHost {
    sift_f2_bridge_granule_excluded: sift_pg_agg_exec::f2::bridge_stream::sift_f2_bridge_granule_excluded,
    sift_f2_tid_range_excludes: sift_pg_agg_exec::f2::bridge_stream::sift_f2_tid_range_excludes,
    sift_rs_card_estimate: sift_pg_agg_plan::plan::cost::model::sift_rs_card_estimate,
    sift_agg_spec_count_only: sift_pg_agg_plan::plan::group::driver::sift_agg_spec_count_only,
    sift_index_quarantined: sift_pg_agg_plan_cold::plan::maint::entry::sift_index_quarantined,
    sift_agg_spec_cubeable: sift_pg_agg_plan::plan::node::misc::sift_agg_spec_cubeable,
    sift_scope_key_code: sift_pg_agg_plan::plan::scope::keymap::sift_scope_key_code,
    scope_route_member: sift_pg_agg_plan::plan::scope::keys_cube::keys::scope_route_member,
    scope_upper_paths: sift_pg_agg_plan::plan::scope::plan_driver::scope_upper_paths,
    scope_route_key: sift_pg_agg_plan::plan::scope::topk_route::scope_route_key,
    scope_topk_paths: sift_pg_agg_plan::plan::scope::topk_route::scope_topk_paths,
    sift_agg_elem_cells_ok_f2: sift_pg_agg_plan::plan::unnest::cells::vqual::sift_agg_elem_cells_ok_f2,
    sift_agg_elem_filter_only: sift_pg_agg_plan::plan::unnest::cells::vqual::sift_agg_elem_filter_only,
    sift_unnest_any: sift_pg_agg_plan::plan::unnest::cursor::sift_unnest_any,
    sift_unnest_count_codes: |code0, valid0, code1, valid1, ncodes1, sel, lo, hi, cells| unsafe {
        sift_pg_agg_plan::plan::unnest::cursor::sift_unnest_count_codes(
            sift_pg_agg_plan::plan::unnest::cursor::SiftUnnestCountCodesArgs {
                code0,
                valid0,
                code1,
                valid1,
                ncodes1,
                sel,
                lo,
                hi,
                cells,
            },
        )
    },
    sift_unnest_done: sift_pg_agg_plan::plan::unnest::cursor::sift_unnest_done,
    sift_unnest_elem_mask: sift_pg_agg_plan::plan::unnest::cursor::sift_unnest_elem_mask,
    sift_unnest_expand: sift_pg_agg_plan::plan::unnest::cursor::sift_unnest_expand,
    sift_unnest_semi: sift_pg_agg_plan::plan::unnest::cursor::sift_unnest_semi,
    sift_unnest_weights: sift_pg_agg_plan::plan::unnest::cursor::sift_unnest_weights,
    sift_agg_elem_eval_open: sift_pg_agg_plan::plan::unnest::test_eval::sift_agg_elem_eval_open,
    sift_pg_map_granule_rows: crate::f2::agg::leaf::ops::map_a::sift_pg_map_granule_rows,
    f2_rel_fields: crate::f2::agg::leaf::pg_req::f2_rel_fields,
    sift_f2_deferred_leaf_zone: crate::f2::agg::leaf::trampolines_ext::sift_f2_deferred_leaf_zone,
    sift_f2_deferred_load_elems: crate::f2::agg::leaf::trampolines_ext::sift_f2_deferred_load_elems,
    sift_f2_ops_leaf_holds: crate::f2::agg::leaf::trampolines_ext::sift_f2_ops_leaf_holds,
    sift_f2_part_dicts_answer: crate::f2::agg::leaf::trampolines_ext::sift_f2_part_dicts_answer,
    sift_f2_prefetch_window: |rel, s, pin, pp, schema, dir, zones, bz, g0, w, tix, snap, oz, oe, px| unsafe {
        crate::f2::agg::leaf::trampolines_ext::sift_f2_prefetch_window(
            crate::f2::agg::leaf::trampolines_ext::SiftF2PrefetchWindowArgs {
                rel,
                s,
                pin,
                pp,
                schema,
                dir,
                zones,
                bz,
                g0,
                w,
                tix,
                snap,
                oz,
                oe,
                px,
            },
        )
    },
    sift_f2_scan_pinned_frontier: |rel, s, schema, pin, pp, spans, nspans, px, snap| unsafe {
        crate::f2::agg::leaf::trampolines_ext::sift_f2_scan_pinned_frontier(
            crate::f2::agg::leaf::trampolines_ext::SiftF2ScanPinnedFrontierArgs {
                rel,
                s,
                schema,
                pin,
                pp,
                spans,
                nspans,
                px,
                snap,
            },
        )
    },
    sift_f2_scan_point: crate::f2::agg::leaf::trampolines_ext::sift_f2_scan_point,
    sift_f2_scan_sink: crate::f2::agg::leaf::trampolines_ext::sift_f2_scan_sink,
    sift_f2_scan_sink_maybe: crate::f2::agg::leaf::trampolines_ext::sift_f2_scan_sink_maybe,
    sift_f2_scan_stride_begin: crate::f2::agg::leaf::trampolines_ext::sift_f2_scan_stride_begin,
    sift_f2_scan_stride_mask: crate::f2::agg::leaf::trampolines_ext::sift_f2_scan_stride_mask,
    sift_f2_walk_units_frontier: |rel, s, plan, snap, staged, nstaged, fn_cb, arg| unsafe {
        crate::f2::agg::leaf::trampolines_ext::sift_f2_walk_units_frontier(
            crate::f2::agg::leaf::trampolines_ext::SiftF2WalkUnitsFrontierArgs {
                rel,
                s,
                plan,
                snap,
                staged,
                nstaged,
                fn_cb,
                arg,
            },
        )
    },
    sift_f2_zones_answer: crate::f2::agg::leaf::trampolines_ext::sift_f2_zones_answer,
    sift_store_prefetch_advance: crate::f2::agg::leaf::trampolines_ext::sift_store_prefetch_advance,
    sift_store_prefetch_close: crate::f2::agg::leaf::trampolines_ext::sift_store_prefetch_close,
    sift_store_prefetch_morsel: crate::f2::agg::leaf::trampolines_ext::sift_store_prefetch_morsel,
    sift_store_prefetch_window: crate::f2::agg::leaf::trampolines_ext::sift_store_prefetch_window,
    sift_agg_derived_preagg_share: |heap, index, base| unsafe {
        crate::f2::agg::preagg::core::cost_memo::sift_agg_derived_preagg_share(&*heap, &*index, &*base)
    },
    sift_agg_preagg_compile_qual: crate::f2::agg::preagg::core::pred::sift_agg_preagg_compile_qual,
    sift_agg_preagg_row_dim: crate::f2::agg::preagg::core::sift_agg_preagg_row_dim,
    sift_agg_preagg_find_cal_dim: |o, cd, raw_leaf, phys_leaf, target_stride, origin, date_source| unsafe {
        crate::f2::agg::preagg::dist::bind::sift_agg_preagg_find_cal_dim(
            o,
            &*cd.cast(),
            raw_leaf,
            phys_leaf,
            target_stride,
            origin,
            date_source,
        )
    },
    sift_agg_preagg_find_dim_kind: |cd, leaf, kind| unsafe {
        crate::f2::agg::preagg::dist::sift_agg_preagg_find_dim_kind(&*cd.cast(), leaf, kind)
    },
    sift_agg_preagg_find_dim: |cd, leaf| unsafe {
        crate::f2::agg::preagg::elem::dicts::sift_agg_preagg_find_dim(&*cd.cast(), leaf)
    },
    sift_agg_preagg_find_dist: |cd, leaf| unsafe {
        crate::f2::agg::preagg::elem::dicts::sift_agg_preagg_find_dist(&*cd.cast(), leaf)
    },
    sift_agg_preagg_find_meas: |cd, leaf| unsafe {
        crate::f2::agg::preagg::elem::dicts::sift_agg_preagg_find_meas(&*cd.cast(), leaf)
    },
    sift_agg_preagg_fn_map: crate::f2::agg::preagg::elem::dicts::sift_agg_preagg_fn_map,
    sift_agg_preagg_fn_ok: crate::f2::agg::preagg::elem::dicts::sift_agg_preagg_fn_ok,
    sift_agg_preagg_fcols_cubeable: crate::f2::agg::preagg::filter::sift_agg_preagg_fcols_cubeable,
    sift_agg_colstat_forget: crate::f2::agg::stats::colstat::sift_agg_colstat_forget,
    sift_f2_call_part_sink: crate::f2::agg::proj::ord_ops_ext::sift_f2_call_part_sink,
    sift_f2_call_sink: crate::f2::agg::proj::ord_ops_ext::sift_f2_call_sink,
    sift_f2_agg_range_prune: crate::f2::agg::proj::qual::sift_f2_agg_range_prune,
    sift_f2_scan_bridge_granule_miss: crate::f2::agg::scan::bridge::sift_f2_scan_bridge_granule_miss,
    sift_f2_scan_bridge_part_skip: crate::f2::agg::scan::bridge::sift_f2_scan_bridge_part_skip,
    sift_f2_scan_bridge_probe: |rel,
                                s,
                                cd_map,
                                g,
                                lg,
                                v,
                                dg,
                                px,
                                pend_hit,
                                snap,
                                active,
                                tids_out,
                                dead_out,
                                any_dead_out,
                                dv_done_out| unsafe {
        crate::f2::agg::scan::bridge::sift_f2_scan_bridge_probe(
            crate::f2::agg::scan::bridge::SiftF2ScanBridgeProbeArgs {
                rel,
                s,
                cd_map,
                g,
                lg,
                v,
                dg,
                px,
                pend_hit,
                snap,
                active,
                tids_out,
                dead_out,
                any_dead_out,
                dv_done_out,
            },
        )
    },
    sift_f2_scan_slab_bridge: crate::f2::agg::scan::bridge::sift_f2_scan_slab_bridge,
    sift_f2_scan_tid_granule_miss: crate::f2::agg::scan::bridge::sift_f2_scan_tid_granule_miss,
    sift_f2_scan_tid_part_skip: crate::f2::agg::scan::bridge::sift_f2_scan_tid_part_skip,
    sift_f2_colview_decoded_bytes: crate::f2::agg::scan::chunk_filter::sift_f2_colview_decoded_bytes,
    sift_f2_scan_decode_payload_views: |sc, schema, v, n, rows, nrows, views| unsafe {
        crate::f2::agg::scan::chunk_filter::sift_f2_scan_decode_payload_views(
            sc,
            &*schema.cast(),
            v,
            n,
            rows,
            nrows,
            views.cast(),
        )
    },
    sift_f2_scan_decode_pred_views: |s, schema, v, decided, n, rows, nrows, views| unsafe {
        crate::f2::agg::scan::chunk_filter::sift_f2_scan_decode_pred_views(
            crate::f2::agg::scan::chunk_filter::SiftF2ScanDecodePredViewsArgs {
                s,
                schema,
                v,
                decided,
                n,
                rows,
                nrows,
                views,
            },
        )
    },
    sift_f2_pending_granule: crate::f2::agg::scan::fetch_part::sift_f2_pending_granule,
    sift_f2_scan_lead_range: crate::f2::agg::proj::ordered_tuples::sift_f2_scan_lead_range,
    sift_f2_scan_set_plan: crate::f2::agg::scan::fetch_part::sift_f2_scan_set_plan,
    sift_f2_scan_set_bridge: crate::f2::agg::scan::fetch_part::sift_f2_scan_set_bridge,
    sift_f2_scan_skip_parts: crate::f2::agg::scan::fetch_part::sift_f2_scan_skip_parts,
    sift_f2_scan_used_cols: |sc, schema, used, all_used| unsafe {
        crate::f2::agg::scan::fetch_part::sift_f2_scan_used_cols(sc, &*schema.cast(), used, all_used)
    },
    sift_f2_heap_verdict: crate::f2::agg::scan::verdict::sift_f2_heap_verdict,
    sift_f2_row_verdict: |schema, sc, views, decided, r| unsafe {
        crate::f2::agg::scan::verdict::sift_f2_row_verdict(&*schema.cast(), sc, views.cast(), decided, r)
    },
    sift_f2_scan_window: crate::f2::agg::scan::verdict::sift_f2_scan_window,
    sift_f2_entry_meets_keys: crate::f2::agg::scan::zones::sift_f2_entry_meets_keys,
    sift_f2_prune_exclude_part: |rel, zones, nzones, schema, part, zs, zone_by_leaf, g, nrows, exc, nexc| unsafe {
        crate::f2::agg::scan::zones::sift_f2_prune_exclude_part(
            crate::f2::agg::scan::zones::SiftF2PruneExcludePartArgs {
                rel,
                zones,
                nzones,
                schema,
                part,
                zs,
                zone_by_leaf,
                g,
                nrows,
                exc,
                nexc,
            },
        )
    },
    sift_f2_prune_preload_zones: |rel, zones, nzones, part, zs, zone_by_leaf| unsafe {
        crate::f2::agg::scan::zones::sift_f2_prune_preload_zones(
            &*rel,
            zones.cast(),
            nzones,
            part,
            zs,
            zone_by_leaf.cast(),
        )
    },
    sift_f2_sparse_preload_zones: |rel, part, zs, schema, preds, npreds, gids, ng, pred_z, has_pred_z| unsafe {
        crate::f2::agg::scan::zones::sift_f2_sparse_preload_zones(
            crate::f2::agg::scan::zones::SiftF2SparsePreloadZonesArgs {
                rel,
                part,
                zs,
                schema,
                preds,
                npreds,
                gids,
                ng,
                pred_z,
                has_pred_z,
            },
        )
    },
    sift_f2_zones_exclude_part: |rel, s, schema, part, zs, zone_by_leaf, g, nrows, exc, nexc| unsafe {
        crate::f2::agg::scan::zones::sift_f2_zones_exclude_part(
            crate::f2::agg::scan::zones::SiftF2ZonesExcludePartArgs {
                rel: rel.as_ptr(),
                s: s.as_ptr(),
                schema,
                part,
                zs,
                zone_by_leaf,
                g,
                nrows,
                exc,
                nexc,
            },
        )
    },
    sift_f2_zones_filter_batch: |rel, s, schema, part, zs, zone_by_leaf, gids, gds, ng, exc, nexc| unsafe {
        crate::f2::agg::scan::zones::sift_f2_zones_filter_batch(
            crate::f2::agg::scan::zones::SiftF2ZonesFilterBatchArgs {
                rel: rel.as_ptr(),
                s: s.as_ptr(),
                schema,
                part,
                zs,
                zone_by_leaf,
                gids,
                gds,
                ng,
                exc,
                nexc,
            },
        )
    },
    sift_f2_prune_leaves: crate::f2::agg::scan::zones::sift_f2_prune_leaves,
    sift_f2_zone_admits: |rel, schema, pin, z, g, nrows, exc, nexc, phys| unsafe {
        crate::f2::agg::scan::zones::sift_f2_zone_admits(crate::f2::agg::scan::zones::SiftF2ZoneAdmitsArgs {
            rel,
            schema,
            pin,
            z,
            g,
            nrows,
            exc,
            nexc,
            phys,
        })
    },
    sift_f2_zones_exclude: |rel, s, schema, pin, g, nrows, exc, nexc| unsafe {
        crate::f2::agg::scan::zones::sift_f2_zones_exclude(crate::f2::agg::scan::zones::SiftF2ZonesExcludeArgs {
            rel,
            s,
            schema,
            pin,
            g,
            nrows,
            exc,
            nexc,
        })
    },
    sift_f2_zones_leaves: crate::f2::agg::scan::zones::sift_f2_zones_leaves,
    sift_f2_pull_stats: crate::f2::agg::sink::core::sift_f2_pull_stats,
    sift_aux_check: crate::f2::agg::source::check_aux_api::sift_aux_check,
    sift_aux_check_absent: crate::f2::agg::source::check_aux_api::sift_aux_check_absent,
    sift_aux_checked: crate::f2::agg::source::check_aux_api::sift_aux_checked,
    sift_aux_schema: crate::f2::agg::source::check_aux_api::sift_aux_schema,
    sift_f2_collation_undecided: crate::f2::agg::source::pred::eval::sift_f2_collation_undecided,
    sift_f2_pred_int_refuse: crate::f2::agg::source::pred::eval::sift_f2_pred_int_refuse,
    sift_f2_pred_row: crate::f2::agg::source::pred::eval::sift_f2_pred_row,
    sift_f2_undecided: crate::f2::agg::source::pred::eval::sift_f2_undecided,
    sift_f2_pred_i64_set: crate::f2::agg::source::pred::sift_f2_pred_i64_set,
    sift_f2_pred_sets_new: crate::f2::agg::source::pred::set::sift_f2_pred_sets_new,
    sift_store_prefetch_was_offered: crate::f2::agg::source::store_ops_prefetch::sift_store_prefetch_was_offered,
    sift_store_gen_skipped: crate::f2::agg::source::store_prune::sift_store_gen_skipped,
    sift_store_time_may_hold: crate::f2::agg::source::store_prune::sift_store_time_may_hold,
    sift_r3_rs_num64_datum: |key, scale, out, err| unsafe {
        sift_pg_base::guard::result_to_status(
            err,
            crate::f2::agg::proj::qual_store::sift_r3_rs_num64_datum(key, scale).map(|val| {
                sift_pg_base::guard::write_opt(out, val);
            }),
        )
    },
    sift_col_plan_synopsis_has_preagg: |rel, plan, known_out| unsafe {
        crate::f2::agg::stats::synopsis::sift_col_plan_synopsis_has_preagg(&*rel, plan, known_out)
    },
    sift_col_plan_synopsis_has_preagg_meta: |rel, known_out| unsafe {
        crate::f2::agg::stats::synopsis::sift_col_plan_synopsis_has_preagg_meta(&*rel, known_out)
    },
    sift_col_plan_synopsis_refresh: crate::f2::agg::stats::synopsis::sift_col_plan_synopsis_refresh,
    fmix64: crate::f2::agg::two::core::spine::fmix64,
};
