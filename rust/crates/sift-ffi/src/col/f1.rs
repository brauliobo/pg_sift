pub(super) const COL_F1: sift_pg_col::host::f1::F1Host = sift_pg_col::host::f1::F1Host {
    #[cfg(feature = "host-pg")]
    sift_col_returns_str: crate::f1::amscan::core::sift_col_returns_str,
    #[cfg(feature = "host-pg")]
    sift_rs_conn_enable: crate::f1::conn::driver::sift_rs_conn_enable,
    #[cfg(feature = "host-pg")]
    sift_rs_conn_inserted_rows: crate::f1::conn::driver::sift_rs_conn_inserted_rows,
    #[cfg(feature = "host-pg")]
    sift_conn_integer_type: crate::f1::conn::decl::sift_conn_integer_type,
    #[cfg(feature = "host-pg")]
    sift_conn_parse: crate::f1::conn::decl::sift_conn_parse,
    #[cfg(feature = "host-pg")]
    sift_conn_specs_free: crate::f1::conn::decl::sift_conn_specs_free,
    #[cfg(feature = "host-pg")]
    sift_conn_keys_free: crate::f1::conn::sift_conn_keys_free,
    #[cfg(feature = "host-pg")]
    sift_conn_tags_add: crate::f1::conn::sift_conn_tags_add,
    #[cfg(feature = "host-pg")]
    sift_conn_why_name: crate::f1::conn::sift_conn_why_name,
    #[cfg(feature = "host-pg")]
    sift_rs_conn_changed: |heap, index, stamp, snap, cap, adds, mode, tags, keys_out, out| unsafe {
        crate::f1::conn::sift_rs_conn_changed(crate::f1::conn::SiftRsConnChangedArgs {
            heap,
            index,
            stamp,
            snap,
            cap,
            adds,
            mode,
            tags,
            keys_out,
            out,
        })
    },
    #[cfg(feature = "host-pg")]
    sift_rs_conn_gen: crate::f1::conn::sift_rs_conn_gen,
    #[cfg(feature = "host-pg")]
    sift_rs_conn_take: crate::f1::conn::sift_rs_conn_take,
    sift_colk_cut_near: crate::f1::core::order_bound::sift_colk_cut_near,
    sift_col_decimal_to_w128: crate::f1::core::wide::sift_col_decimal_to_w128,
    sift_col_numimg_from_text: crate::f1::core::wide::sift_col_numimg_from_text,
    sift_col_numimg_to_text: crate::f1::core::wide::sift_col_numimg_to_text,
    sift_col_w128_to_decimal: crate::f1::core::wide::sift_col_w128_to_decimal,
    sift_dv_slots_of: crate::f1::dml::tomb_dv::sift_dv_slots_of,
    #[cfg(feature = "host-pg")]
    sift_rs_ks_ensure_all: crate::f1::ks::rel::sift_rs_ks_ensure_all,
    #[cfg(feature = "host-pg")]
    sift_rs_ks_find: crate::f1::ks::rel::sift_rs_ks_find,
    #[cfg(feature = "host-pg")]
    sift_rs_ks_finish_drops: crate::f1::ks::rel::sift_rs_ks_finish_drops,
    #[cfg(feature = "host-pg")]
    sift_rs_ks_finish_layout: crate::f1::ks::rel::sift_rs_ks_finish_layout,
    #[cfg(feature = "host-pg")]
    sift_rs_ks_follow_names: crate::f1::ks::rel::sift_rs_ks_follow_names,
    #[cfg(feature = "host-pg")]
    sift_rs_ks_follow_owner: crate::f1::ks::rel::sift_rs_ks_follow_owner,
    #[cfg(feature = "host-pg")]
    sift_rs_ks_note_drop: crate::f1::ks::rel::sift_rs_ks_note_drop,
    #[cfg(feature = "host-pg")]
    sift_rs_ks_close: crate::f1::ks::run::sift_rs_ks_close,
    #[cfg(feature = "host-pg")]
    sift_rs_ks_find_code: crate::f1::ks::run::sift_rs_ks_find_code,
    #[cfg(feature = "host-pg")]
    sift_rs_ks_name_matches: crate::f1::ks::run::sift_rs_ks_name_matches,
    #[cfg(feature = "host-pg")]
    sift_rs_ks_open_epoch: crate::f1::ks::run::sift_rs_ks_open_epoch,
    #[cfg(feature = "host-pg")]
    sift_rs_ks_refresh: crate::f1::ks::run::sift_rs_ks_refresh,
    #[cfg(feature = "host-pg")]
    sift_rs_ks_string: crate::f1::ks::run::sift_rs_ks_string,
    #[cfg(feature = "host-pg")]
    sift_rs_ks_word_codes: |ks_ptr,
                            words,
                            nwords,
                            out_ptr,
                            nout_ptr,
                            cap_ptr,
                            all_matched_out,
                            limit,
                            room_out,
                            err| unsafe {
        crate::f1::ks::run::sift_rs_ks_word_codes(crate::f1::ks::run::SiftRsKsWordCodesArgs {
            ks_ptr,
            words,
            nwords,
            out_ptr,
            nout_ptr,
            cap_ptr,
            all_matched_out,
            limit,
            room_out,
            err,
        })
    },
    #[cfg(feature = "host-pg")]
    sift_rs_ks_collect_old_extents: crate::f1::ks::run_write::sift_rs_ks_collect_old_extents,
    #[cfg(feature = "host-pg")]
    sift_rs_ks_intern: crate::f1::ks::run_write::sift_rs_ks_intern,
    #[cfg(feature = "host-pg")]
    sift_rs_ks_merge_current_check: crate::f1::ks::run_write::sift_rs_ks_merge_current_check,
    #[cfg(feature = "host-pg")]
    sift_rs_col_fold_due: crate::f1::maint::fold::sift_rs_col_fold_due,
    #[cfg(feature = "host-pg")]
    sift_rs_col_fold_marks: crate::f1::maint::fold::sift_rs_col_fold_marks,
    #[cfg(feature = "host-pg")]
    sift_rs_maint_wbuf_read_due_idx:
        crate::f1::maint::merge::driver::sift_rs_maint_wbuf_read_due_idx,
    #[cfg(feature = "host-pg")]
    sift_rs_col_adopt_partitions: crate::f1::maint::ops::sift_rs_col_adopt_partitions,
    sift_cpagg_auto_list: crate::f1::pagg::opt::sift_cpagg_auto_list,
    sift_cpagg_leaf_list: crate::f1::pagg::opt::sift_cpagg_leaf_list,
    sift_cpagg_calendar_syntax: crate::f1::pagg::opt_parse::sift_cpagg_calendar_syntax,
    sift_cpagg_rollup_syntax: crate::f1::pagg::opt_parse::sift_cpagg_rollup_syntax,
    sift_cpagg_rows_syntax: crate::f1::pagg::opt_parse::sift_cpagg_rows_syntax,
    sift_cpagg_syntax: crate::f1::pagg::opt_parse::sift_cpagg_syntax,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    col_leaf_fold_check_impl: crate::f1::root::rel_cache_api::col_leaf_fold_check_impl,
    #[cfg(feature = "host-pg")]
    col_pre_stats_impl: crate::f1::root::rel_cache_api::col_pre_stats_impl,
    #[cfg(feature = "host-pg")]
    row_key_attno_impl: crate::f1::root::rowkey::row_key_attno_impl,
    #[cfg(feature = "host-pg")]
    sift_col_row_key_check: crate::f1::root::rowkey::sift_col_row_key_check,
    #[cfg(feature = "host-pg")]
    sift_col_row_key_on: crate::f1::root::rowkey::sift_col_row_key_on,
    #[cfg(feature = "host-pg")]
    sift_col_track_on: crate::f1::root::rowkey::sift_col_track_on,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_changed_emit: crate::f1::root::test_scope_sql::sift_rs_test_changed_emit,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_i64_contains: crate::f1::root::test_scope_sql::sift_rs_test_i64_contains,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_scope_expand_emit: crate::f1::root::test_scope_sql::sift_rs_test_scope_expand_emit,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_scope_floor_emit: crate::f1::root::test_scope_sql::sift_rs_test_scope_floor_emit,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_scope_legs_emit: crate::f1::root::test_scope_sql::sift_rs_test_scope_legs_emit,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_scope_price_sql: crate::f1::root::test_scope_sql::sift_rs_test_scope_price_sql,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_scope_stamps_emit: crate::f1::root::test_scope_sql::sift_rs_test_scope_stamps_emit,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_take_or_gen_tuple: |fcinfo, mode, a_i64, b_u64, c_u32, b_f64, flag, why, out| unsafe {
        crate::f1::root::test_scope_sql::sift_rs_test_take_or_gen_tuple(
            crate::f1::root::test_scope_sql::SiftRsTestTakeOrGenTupleArgs {
                fcinfo,
                mode,
                a_i64,
                b_u64,
                c_u32,
                b_f64,
                flag,
                why,
                out,
            },
        )
    },
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_page_tombs: crate::f1::root::test_sql::sift_rs_test_page_tombs,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_part_bounds: crate::f1::root::test_sql::sift_rs_test_part_bounds,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_seg_inspect: |which,
                               rsi,
                               index,
                               mcxt,
                               segs,
                               nsegs,
                               leaf,
                               arg_i64,
                               s_ptr,
                               s_len,
                               op_code,
                               err| unsafe {
        crate::f1::root::test_sql::sift_rs_test_seg_inspect(
            crate::f1::root::test_sql::SiftRsTestSegInspectArgs {
                which,
                rsi,
                index,
                mcxt,
                segs,
                nsegs,
                leaf,
                arg_i64,
                s_ptr,
                s_len,
                op_code,
                err,
            },
        )
    },
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_sort_tombs_by_seq: crate::f1::root::test_sql::sift_rs_test_sort_tombs_by_seq,
    #[cfg(feature = "host-pg")]
    sift_rs_col_log: crate::f1::root::tomblog::sift_rs_col_log,
    #[cfg(feature = "host-pg")]
    sift_rs_col_log_cache_stats: crate::f1::root::tomblog::sift_rs_col_log_cache_stats,
    #[cfg(feature = "host-pg")]
    sift_rs_col_log_create: crate::f1::root::tomblog::sift_rs_col_log_create,
    #[cfg(feature = "host-pg")]
    sift_rs_col_filter_group: crate::f1::scan::filter::sift_rs_col_filter_group,
    #[cfg(feature = "host-pg")]
    sift_rs_col_filter_points: crate::f1::scan::filter::sift_rs_col_filter_points,
    #[cfg(feature = "host-pg")]
    sift_rs_col_vet: crate::f1::scan::filter::sift_rs_col_vet,
    #[cfg(feature = "host-pg")]
    sift_rs_col_read: crate::f1::scan::read::ops::sift_rs_col_read,
    #[cfg(feature = "host-pg")]
    sift_rs_col_tids: crate::f1::scan::read::ops::sift_rs_col_tids,
    #[cfg(feature = "host-pg")]
    sift_col_counters: crate::f1::scan::source::ops::sift_col_counters,
    #[cfg(feature = "host-pg")]
    sift_col_def: crate::f1::scan::source::ops::sift_col_def,
    #[cfg(feature = "host-pg")]
    sift_col_ncols: crate::f1::scan::source::ops::sift_col_ncols,
    #[cfg(feature = "host-pg")]
    sift_col_sel_count: crate::f1::scan::source::ops::sift_col_sel_count,
    #[cfg(feature = "host-pg")]
    sift_col_sel_idx: crate::f1::scan::source::ops::sift_col_sel_idx,
    #[cfg(feature = "host-pg")]
    sift_rs_col_begin_zones: |src, preds, npreds, zones, nzones, sb_lo, sb_hi, err| unsafe {
        crate::f1::scan::source::ops::sift_rs_col_begin_zones(
            crate::f1::scan::source::ops::SiftRsColBeginZonesArgs {
                src,
                preds,
                npreds,
                zones,
                nzones,
                sb_lo,
                sb_hi,
                err,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_rs_col_close: crate::f1::scan::source::ops::sift_rs_col_close,
    #[cfg(feature = "host-pg")]
    sift_rs_col_next: crate::f1::scan::source::ops::sift_rs_col_next,
    #[cfg(feature = "host-pg")]
    sift_rs_col_open: |heap, index, snapshot, mcxt, flags, view, keys, out, err| unsafe {
        crate::f1::scan::source::ops::sift_rs_col_open(
            crate::f1::scan::source::ops::SiftRsColOpenArgs {
                heap,
                index,
                snapshot,
                mcxt,
                flags,
                view,
                keys,
                out,
                err,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_rs_col_sel_all: crate::f1::scan::source::ops::sift_rs_col_sel_all,
    #[cfg(feature = "host-pg")]
    sift_col_unit_stored: crate::f1::scan::unit::seg::sift_col_unit_stored,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_scope_fill_begin_rel: |mcxt, rel, btree, member, key, rows, out, err| unsafe {
        crate::f1::scope::fill::sift_rs_scope_fill_begin_rel(
            crate::f1::scope::fill::SiftRsScopeFillBeginRelArgs {
                mcxt,
                rel,
                btree,
                member,
                key,
                rows,
                out,
                err,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_rs_scope_fill_end: crate::f1::scope::fill::sift_rs_scope_fill_end,
    #[cfg(feature = "host-pg")]
    sift_rs_scope_fill_expand: |f, scope, fk, nulls, nrows, row_out, key_out, cap_io, out_n| unsafe {
        crate::f1::scope::fill_expand::sift_rs_scope_fill_expand(
            crate::f1::scope::fill_expand::SiftRsScopeFillExpandArgs {
                f,
                scope,
                fk,
                nulls,
                nrows,
                row_out,
                key_out,
                cap_io,
                out_n,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_rs_cseg_close: crate::f1::seg::core_exports::sift_rs_cseg_close,
    #[cfg(feature = "host-pg")]
    sift_rs_cseg_open: crate::f1::seg::core_exports::sift_rs_cseg_open,
    #[cfg(feature = "host-pg")]
    sift_rs_cseg_unit_view: crate::f1::seg::core_exports::sift_rs_cseg_unit_view,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_seg_span: crate::f1::seg::test_set_damage::sift_rs_test_seg_span,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_unit_run_damage: crate::f1::seg::test_set_damage::sift_rs_test_unit_run_damage,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_unit_set_damage: crate::f1::seg::test_set_damage::sift_rs_test_unit_set_damage,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_col_damage_step:
        crate::f1::seg::test_unit_cube_damage::sift_rs_test_col_damage_step,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_unit_cube_damage:
        crate::f1::seg::test_unit_cube_damage::sift_rs_test_unit_cube_damage,
    #[cfg(feature = "host-pg")]
    sift_scope_paid: crate::f1::store::eng::sift_scope_paid,
    #[cfg(feature = "host-pg")]
    sift_scope_paid_flush: crate::f1::store::eng::sift_scope_paid_flush,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_col_pagg_fold: |src,
                                 sc,
                                 dim,
                                 meas,
                                 unitcx,
                                 units_out,
                                 answered_out,
                                 ng_out,
                                 rows_out,
                                 total_out,
                                 cbs| unsafe {
        crate::f1::store_run::test_query::sift_rs_test_col_pagg_fold(
            crate::f1::store_run::test_query::SiftRsTestColPaggFoldArgs {
                src,
                sc,
                dim,
                meas,
                unitcx,
                units_out,
                answered_out,
                ng_out,
                rows_out,
                total_out,
                cbs,
            },
        )
    },
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_col_tids: |rsi, src, top, ntop, grp, ngrp, flags, sb_shift, cbs| unsafe {
        crate::f1::store_run::test_query::sift_rs_test_col_tids(
            crate::f1::store_run::test_query::SiftRsTestColTidsArgs {
                rsi,
                src,
                top,
                ntop,
                grp,
                ngrp,
                flags,
                sb_shift,
                cbs,
            },
        )
    },
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_col_types: |rsi, src, ncols, leaf, tagmask, deftag, mixed, cbs| unsafe {
        crate::f1::store_run::test_query::sift_rs_test_col_types(
            crate::f1::store_run::test_query::SiftRsTestColTypesArgs {
                rsi,
                src,
                ncols,
                leaf,
                tagmask,
                deftag,
                mixed,
                cbs,
            },
        )
    },
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_col_zone_flags: crate::f1::store_run::test_query::sift_rs_test_col_zone_flags,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_col_zones: crate::f1::store_run::test_query::sift_rs_test_col_zones,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_parse_query: |sc,
                               text,
                               mcxt,
                               cbs,
                               out_top,
                               out_ntop,
                               out_grp,
                               out_ngrp,
                               out_gpreds| unsafe {
        crate::f1::store_run::test_query::sift_rs_test_parse_query(
            crate::f1::store_run::test_query::SiftRsTestParseQueryArgs {
                sc,
                text,
                mcxt,
                cbs,
                out_top,
                out_ntop,
                out_grp,
                out_ngrp,
                out_gpreds,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_rs_col_read_lanes: crate::f1::store_run::widescan::sift_rs_col_read_lanes,
    #[cfg(feature = "host-pg")]
    sift_rs_colw_test: |def, typid, op, nvals, vals, isnull, mcxt, t| unsafe {
        crate::f1::store_run::widescan::sift_rs_colw_test(
            crate::f1::store_run::widescan::SiftRsColwTestArgs {
                def,
                typid,
                op,
                nvals,
                vals,
                isnull,
                mcxt,
                t,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_rs_cwbuf_arena_gc: crate::f1::wbuf::arena::ops::sift_rs_cwbuf_arena_gc,
    #[cfg(feature = "host-pg")]
    sift_rs_wbuf_arena_test_slots: crate::f1::wbuf::arena::ops::sift_rs_wbuf_arena_test_slots,
    #[cfg(feature = "host-pg")]
    sift_cwbuf_key_reads_reset: crate::f1::wbuf::batches::sift_cwbuf_key_reads_reset,
    #[cfg(feature = "host-pg")]
    sift_cwbuf_last_set: crate::f1::wbuf::batches::sift_cwbuf_last_set,
    #[cfg(feature = "host-pg")]
    sift_cwbuf_key_leaf: crate::f1::wbuf::core_wbuf::sift_cwbuf_key_leaf,
    #[cfg(feature = "host-pg")]
    sift_rs_cwbuf_summary: crate::f1::wbuf::lookup::sift_rs_cwbuf_summary,
    #[cfg(feature = "host-pg")]
    sift_rs_cwbuf_seal: crate::f1::wbuf::pending::sift_rs_cwbuf_seal,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_wbuf_append: |index, sc, seed, first, n, busy, cbs, crossed_out| unsafe {
        crate::f1::wbuf::test_sql::sift_rs_test_wbuf_append(
            crate::f1::wbuf::test_sql::SiftRsTestWbufAppendArgs {
                index,
                sc,
                seed,
                first,
                n,
                busy,
                cbs,
                crossed_out,
            },
        )
    },
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_wbuf_batches: |rsinfo,
                                index,
                                sc,
                                mcxt,
                                segs,
                                nsegs,
                                snap_ver,
                                seed,
                                shared,
                                dirver,
                                cbs| unsafe {
        crate::f1::wbuf::test_sql::sift_rs_test_wbuf_batches(
            crate::f1::wbuf::test_sql::SiftRsTestWbufBatchesArgs {
                rsinfo,
                index,
                sc,
                mcxt,
                segs,
                nsegs,
                snap_ver,
                seed,
                shared,
                dirver,
                cbs,
            },
        )
    },
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_wbuf_delete: crate::f1::wbuf::test_sql::sift_rs_test_wbuf_delete,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_wbuf_inspect: |rsinfo, index, sc, segs, nsegs, want_pages, cbs, err| unsafe {
        crate::f1::wbuf::test_sql::sift_rs_test_wbuf_inspect(
            crate::f1::wbuf::test_sql::SiftRsTestWbufInspectArgs {
                rsinfo,
                index,
                sc,
                segs,
                nsegs,
                want_pages,
                cbs,
                err,
            },
        )
    },
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_wbuf_keyed: |rsinfo,
                              index,
                              sc,
                              mcxt,
                              segs,
                              nsegs,
                              snap_ver,
                              seed,
                              key_leaf,
                              any_range,
                              lo,
                              hi,
                              cbs| unsafe {
        crate::f1::wbuf::test_sql::sift_rs_test_wbuf_keyed(
            crate::f1::wbuf::test_sql::SiftRsTestWbufKeyedArgs {
                rsinfo,
                index,
                sc,
                mcxt,
                segs,
                nsegs,
                snap_ver,
                seed,
                key_leaf,
                any_range,
                lo,
                hi,
                cbs,
            },
        )
    },
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_wbuf_rows: |rsinfo, index, sc, mcxt, segs, nsegs, seed, cbs| unsafe {
        crate::f1::wbuf::test_sql::sift_rs_test_wbuf_rows(
            crate::f1::wbuf::test_sql::SiftRsTestWbufRowsArgs {
                rsinfo,
                index,
                sc,
                mcxt,
                segs,
                nsegs,
                seed,
                cbs,
            },
        )
    },
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_wbuf_set_small: crate::f1::wbuf::test_sql::sift_rs_test_wbuf_set_small,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_wbuf_special: crate::f1::wbuf::test_sql::sift_rs_test_wbuf_special,
};
