//! The functions `sift-pg-col` calls back into, registered by [`crate::sift_rs_init`].

pub(crate) static COL_HOST: sift_pg_col::host::ColHost = sift_pg_col::host::ColHost {
    agg: sift_pg_col::host::agg::AggHost {
        #[cfg(feature = "host-pg")]
        sift_pf_batch: crate::agg::exec::f2::prefetch::sift_pf_batch,
        #[cfg(feature = "host-pg")]
        sift_pf_free: crate::agg::exec::f2::prefetch::sift_pf_free,
        #[cfg(feature = "host-pg")]
        sift_pf_plan: crate::agg::exec::f2::prefetch::sift_pf_plan,
        sift_gpu_dead_count: crate::agg::exec::gpu::units::sift_gpu_dead_count,
        #[cfg(feature = "host-pg")]
        sift_gpu_blob_unwrap: crate::agg::exec::gpu::unwrap::sift_gpu_blob_unwrap,
        #[cfg(feature = "host-pg")]
        sift_rs_col_att_arr_mode: crate::agg::plan::maint::col_am::sift_rs_col_att_arr_mode,
        #[cfg(feature = "host-pg")]
        sift_rs_col_bpchar_pad_spaces: crate::agg::plan::maint::col_am::sift_rs_col_bpchar_pad_spaces,
        #[cfg(feature = "host-pg")]
        sift_rs_col_bpchar_trimmed_len: crate::agg::plan::maint::col_am::sift_rs_col_bpchar_trimmed_len,
        #[cfg(feature = "host-pg")]
        sift_rs_col_chain_root_hit: crate::agg::plan::maint::col_am::sift_rs_col_chain_root_hit,
        #[cfg(feature = "host-pg")]
        sift_rs_col_conn_cand_wants_major: crate::agg::plan::maint::col_am::sift_rs_col_conn_cand_wants_major,
        #[cfg(feature = "host-pg")]
        sift_rs_col_conn_parent_err: crate::agg::plan::maint::col_am::sift_rs_col_conn_parent_err,
        #[cfg(feature = "host-pg")]
        sift_rs_col_conn_rk_auto_or_off: crate::agg::plan::maint::col_am::sift_rs_col_conn_rk_auto_or_off,
        #[cfg(feature = "host-pg")]
        sift_rs_col_eval_att_leaves: crate::agg::plan::maint::col_am::sift_rs_col_eval_att_leaves,
        #[cfg(feature = "host-pg")]
        sift_rs_col_is_scope_journal: crate::agg::plan::maint::col_am::sift_rs_col_is_scope_journal,
        #[cfg(feature = "host-pg")]
        sift_rs_col_key_cut_auto: crate::agg::plan::maint::col_am::sift_rs_col_key_cut_auto,
        #[cfg(feature = "host-pg")]
        sift_rs_col_key_order_auto: crate::agg::plan::maint::col_am::sift_rs_col_key_order_auto,
        #[cfg(feature = "host-pg")]
        sift_rs_col_key_order_auto_pending: crate::agg::plan::maint::col_am::sift_rs_col_key_order_auto_pending,
        #[cfg(feature = "host-pg")]
        sift_rs_col_paths_unresolved: crate::agg::plan::maint::col_am::sift_rs_col_paths_unresolved,
        #[cfg(feature = "host-pg")]
        sift_rs_col_rekey_matches_any: crate::agg::plan::maint::col_am::sift_rs_col_rekey_matches_any,
        #[cfg(feature = "host-pg")]
        sift_rs_col_sql_resolve_major: crate::agg::plan::maint::col_am::sift_rs_col_sql_resolve_major,
        #[cfg(feature = "host-pg")]
        sift_rs_col_track_ctid: crate::agg::plan::maint::col_am::sift_rs_col_track_ctid,
        #[cfg(feature = "host-pg")]
        sift_index_quarantined: crate::agg::plan::maint::entry::sift_index_quarantined,
        #[cfg(feature = "host-pg")]
        sift_quarantine_skips: crate::agg::plan::maint::entry::sift_quarantine_skips,
        #[cfg(feature = "host-pg")]
        sift_keymap_same_kind: crate::agg::plan::scope::col_keys::sift_keymap_same_kind,
        #[cfg(feature = "host-pg")]
        sift_keymap_type: crate::agg::plan::scope::col_keys::sift_keymap_type,
        #[cfg(feature = "host-pg")]
        sift_scope_word_type: crate::agg::plan::scope::col_keys::sift_scope_word_type,
        #[cfg(feature = "host-pg")]
        sift_rs_scope_hop_attrs: crate::agg::plan::scope::journal_guard::sift_rs_scope_hop_attrs,
        #[cfg(feature = "host-pg")]
        sift_rs_scope_journal_rank: crate::agg::plan::scope::journal_guard::sift_rs_scope_journal_rank,
        #[cfg(feature = "host-pg")]
        sift_member_hash: crate::agg::plan::scope::keymap::sift_member_hash,
        sift_rs_scope_parse: crate::agg::plan::scope::options::sift_rs_scope_parse,
        sift_rs_scope_parsed_col: crate::agg::plan::scope::options::sift_rs_scope_parsed_col,
        sift_rs_scope_parsed_drop: crate::agg::plan::scope::options::sift_rs_scope_parsed_drop,
        sift_rs_scope_parsed_get: crate::agg::plan::scope::options::sift_rs_scope_parsed_get,
        sift_rs_scope_parsed_len: crate::agg::plan::scope::options::sift_rs_scope_parsed_len,
    },
    f1: sift_pg_col::host::f1::F1Host {
        #[cfg(feature = "host-pg")]
        sift_col_returns_str: crate::f1::amscan::amscan_core::sift_col_returns_str,
        #[cfg(feature = "host-pg")]
        sift_rs_conn_enable: crate::f1::conn::conn_driver::sift_rs_conn_enable,
        #[cfg(feature = "host-pg")]
        sift_rs_conn_inserted_rows: crate::f1::conn::conn_driver::sift_rs_conn_inserted_rows,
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
        sift_rs_conn_changed: crate::f1::conn::sift_rs_conn_changed,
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
        sift_rs_ks_word_codes: crate::f1::ks::run::sift_rs_ks_word_codes,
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
        sift_rs_maint_wbuf_read_due_idx: crate::f1::maint::merge_driver::sift_rs_maint_wbuf_read_due_idx,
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
        sift_rs_test_take_or_gen_tuple: crate::f1::root::test_scope_sql::sift_rs_test_take_or_gen_tuple,
        #[cfg(all(feature = "host-pg", feature = "testing"))]
        sift_rs_test_page_tombs: crate::f1::root::test_sql::sift_rs_test_page_tombs,
        #[cfg(all(feature = "host-pg", feature = "testing"))]
        sift_rs_test_part_bounds: crate::f1::root::test_sql::sift_rs_test_part_bounds,
        #[cfg(all(feature = "host-pg", feature = "testing"))]
        sift_rs_test_seg_inspect: crate::f1::root::test_sql::sift_rs_test_seg_inspect,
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
        sift_rs_col_begin_zones: crate::f1::scan::source::ops::sift_rs_col_begin_zones,
        #[cfg(feature = "host-pg")]
        sift_rs_col_close: crate::f1::scan::source::ops::sift_rs_col_close,
        #[cfg(feature = "host-pg")]
        sift_rs_col_next: crate::f1::scan::source::ops::sift_rs_col_next,
        #[cfg(feature = "host-pg")]
        sift_rs_col_open: crate::f1::scan::source::ops::sift_rs_col_open,
        #[cfg(feature = "host-pg")]
        sift_rs_col_sel_all: crate::f1::scan::source::ops::sift_rs_col_sel_all,
        #[cfg(feature = "host-pg")]
        sift_col_unit_stored: crate::f1::scan::unit::seg::sift_col_unit_stored,
        #[cfg(all(feature = "host-pg", feature = "testing"))]
        sift_rs_scope_fill_begin_rel: crate::f1::scope::fill::sift_rs_scope_fill_begin_rel,
        #[cfg(feature = "host-pg")]
        sift_rs_scope_fill_end: crate::f1::scope::fill::sift_rs_scope_fill_end,
        #[cfg(feature = "host-pg")]
        sift_rs_scope_fill_expand: crate::f1::scope::fill_expand::sift_rs_scope_fill_expand,
        #[cfg(feature = "host-pg")]
        sift_rs_cseg_close: crate::f1::seg::seg_core_exports::sift_rs_cseg_close,
        #[cfg(feature = "host-pg")]
        sift_rs_cseg_open: crate::f1::seg::seg_core_exports::sift_rs_cseg_open,
        #[cfg(feature = "host-pg")]
        sift_rs_cseg_unit_view: crate::f1::seg::seg_core_exports::sift_rs_cseg_unit_view,
        #[cfg(all(feature = "host-pg", feature = "testing"))]
        sift_rs_test_seg_span: crate::f1::seg::test_set_damage::sift_rs_test_seg_span,
        #[cfg(all(feature = "host-pg", feature = "testing"))]
        sift_rs_test_unit_run_damage: crate::f1::seg::test_set_damage::sift_rs_test_unit_run_damage,
        #[cfg(all(feature = "host-pg", feature = "testing"))]
        sift_rs_test_unit_set_damage: crate::f1::seg::test_set_damage::sift_rs_test_unit_set_damage,
        #[cfg(all(feature = "host-pg", feature = "testing"))]
        sift_rs_test_col_damage_step: crate::f1::seg::test_unit_cube_damage::sift_rs_test_col_damage_step,
        #[cfg(all(feature = "host-pg", feature = "testing"))]
        sift_rs_test_unit_cube_damage: crate::f1::seg::test_unit_cube_damage::sift_rs_test_unit_cube_damage,
        #[cfg(feature = "host-pg")]
        sift_scope_paid: crate::f1::store::eng::sift_scope_paid,
        #[cfg(feature = "host-pg")]
        sift_scope_paid_flush: crate::f1::store::eng::sift_scope_paid_flush,
        #[cfg(all(feature = "host-pg", feature = "testing"))]
        sift_rs_test_col_pagg_fold: crate::f1::store_ops::test_query::sift_rs_test_col_pagg_fold,
        #[cfg(all(feature = "host-pg", feature = "testing"))]
        sift_rs_test_col_tids: crate::f1::store_ops::test_query::sift_rs_test_col_tids,
        #[cfg(all(feature = "host-pg", feature = "testing"))]
        sift_rs_test_col_types: crate::f1::store_ops::test_query::sift_rs_test_col_types,
        #[cfg(all(feature = "host-pg", feature = "testing"))]
        sift_rs_test_col_zone_flags: crate::f1::store_ops::test_query::sift_rs_test_col_zone_flags,
        #[cfg(all(feature = "host-pg", feature = "testing"))]
        sift_rs_test_col_zones: crate::f1::store_ops::test_query::sift_rs_test_col_zones,
        #[cfg(all(feature = "host-pg", feature = "testing"))]
        sift_rs_test_parse_query: crate::f1::store_ops::test_query::sift_rs_test_parse_query,
        #[cfg(feature = "host-pg")]
        sift_rs_col_read_lanes: crate::f1::store_ops::widescan::sift_rs_col_read_lanes,
        #[cfg(feature = "host-pg")]
        sift_rs_colw_test: crate::f1::store_ops::widescan::sift_rs_colw_test,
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
        sift_rs_test_wbuf_append: crate::f1::wbuf::test_sql::sift_rs_test_wbuf_append,
        #[cfg(all(feature = "host-pg", feature = "testing"))]
        sift_rs_test_wbuf_batches: crate::f1::wbuf::test_sql::sift_rs_test_wbuf_batches,
        #[cfg(all(feature = "host-pg", feature = "testing"))]
        sift_rs_test_wbuf_delete: crate::f1::wbuf::test_sql::sift_rs_test_wbuf_delete,
        #[cfg(all(feature = "host-pg", feature = "testing"))]
        sift_rs_test_wbuf_inspect: crate::f1::wbuf::test_sql::sift_rs_test_wbuf_inspect,
        #[cfg(all(feature = "host-pg", feature = "testing"))]
        sift_rs_test_wbuf_keyed: crate::f1::wbuf::test_sql::sift_rs_test_wbuf_keyed,
        #[cfg(all(feature = "host-pg", feature = "testing"))]
        sift_rs_test_wbuf_rows: crate::f1::wbuf::test_sql::sift_rs_test_wbuf_rows,
        #[cfg(all(feature = "host-pg", feature = "testing"))]
        sift_rs_test_wbuf_set_small: crate::f1::wbuf::test_sql::sift_rs_test_wbuf_set_small,
        #[cfg(all(feature = "host-pg", feature = "testing"))]
        sift_rs_test_wbuf_special: crate::f1::wbuf::test_sql::sift_rs_test_wbuf_special,
    },
    f2: sift_pg_col::host::f2::F2Host {
        #[cfg(feature = "host-pg")]
        sift_f2_str_verdict: crate::f2::agg::source::pred::eval::sift_f2_str_verdict,
        #[cfg(feature = "host-pg")]
        sift_f2_icontains_utf8: crate::f2::agg::source::pred::set::sift_f2_icontains_utf8,
        #[cfg(feature = "host-pg")]
        sift_f2_str_pred: crate::f2::agg::source::pred::set::sift_f2_str_pred,
        #[cfg(feature = "host-pg")]
        sift_preagg_buckets_parse: crate::f2::preagg::decl::sift_preagg_buckets_parse,
        #[cfg(feature = "host-pg")]
        sift_preagg_decl_parse: crate::f2::preagg::decl::sift_preagg_decl_parse,
        #[cfg(feature = "host-pg")]
        sift_rs_f2b_btree_memo_get: crate::f2::scope::store::build_cur_bridge::sift_rs_f2b_btree_memo_get,
        #[cfg(feature = "host-pg")]
        sift_rs_f2b_btree_memo_put: crate::f2::scope::store::build_cur_bridge::sift_rs_f2b_btree_memo_put,
        #[cfg(feature = "host-pg")]
        sift_rs_f2b_find_dup_hop: crate::f2::scope::store::build_cur_bridge::sift_rs_f2b_find_dup_hop,
        #[cfg(feature = "host-pg")]
        sift_rs_f2b_select_pair_btree: crate::f2::scope::store::build_cur_bridge::sift_rs_f2b_select_pair_btree,
        #[cfg(feature = "host-pg")]
        sift_rs_f2b_group_journals_by_heap: crate::f2::scope::store::state_extra::sift_rs_f2b_group_journals_by_heap,
        #[cfg(feature = "host-pg")]
        sift_rs_f2b_journal_floor_changed: crate::f2::scope::store::state_extra::sift_rs_f2b_journal_floor_changed,
        #[cfg(feature = "host-pg")]
        sift_rs_f2b_journal_merge_two_path: crate::f2::scope::store::state_extra::sift_rs_f2b_journal_merge_two_path,
        #[cfg(feature = "host-pg")]
        sift_rs_f2b_journal_order_start: crate::f2::scope::store::state_extra::sift_rs_f2b_journal_order_start,
        #[cfg(feature = "host-pg")]
        sift_rs_f2b_managed_journal_comment: crate::f2::scope::store::state_extra::sift_rs_f2b_managed_journal_comment,
        #[cfg(feature = "host-pg")]
        sift_rs_f2b_pending_journal_clear: crate::f2::scope::store::state_extra::sift_rs_f2b_pending_journal_clear,
        #[cfg(feature = "host-pg")]
        sift_rs_f2b_pending_journal_has: crate::f2::scope::store::state_extra::sift_rs_f2b_pending_journal_has,
        #[cfg(feature = "host-pg")]
        sift_rs_f2b_pending_journal_list: crate::f2::scope::store::state_extra::sift_rs_f2b_pending_journal_list,
    },
    f2_part: sift_pg_col::host::f2_part::F2PartHost {
        #[cfg(feature = "host-pg")]
        sift_rs_granule_dict_code: crate::f2::storage::granule::codes::sift_rs_granule_dict_code,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_frame_f8: crate::f2::storage::granule::codes::sift_rs_granule_frame_f8,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_frame_ref: crate::f2::storage::granule::codes::sift_rs_granule_frame_ref,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_frame_str: crate::f2::storage::granule::codes::sift_rs_granule_frame_str,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_point_str: crate::f2::storage::granule::codes::sift_rs_granule_point_str,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_point_str_codes: crate::f2::storage::granule::codes::sift_rs_granule_point_str_codes,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_point_strs: crate::f2::storage::granule::codes::sift_rs_granule_point_strs,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_point_tag: crate::f2::storage::granule::codes::sift_rs_granule_point_tag,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_str_codes_cap: crate::f2::storage::granule::codes::sift_rs_granule_str_codes_cap,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_str_codes_runs: crate::f2::storage::granule::codes::sift_rs_granule_str_codes_runs,
        #[cfg(feature = "host-pg")]
        sift_rs_exc_reader_open: crate::f2::storage::granule::core::ext::sift_rs_exc_reader_open,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_chunk_len: crate::f2::storage::granule::core::ext::sift_rs_granule_chunk_len,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_exc_payload_in: crate::f2::storage::granule::core::ext::sift_rs_granule_exc_payload_in,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_strs_range: crate::f2::storage::granule::core::ext::sift_rs_granule_strs_range,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_tags: crate::f2::storage::granule::core::ext::sift_rs_granule_tags,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_visit_wide: crate::f2::storage::granule::core::ext::sift_rs_granule_visit_wide,
        #[cfg(feature = "host-pg")]
        sift_exc_reader_close: crate::f2::storage::granule::core::sift_exc_reader_close,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_f8: crate::f2::storage::granule::core::sift_rs_granule_f8,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_ints: crate::f2::storage::granule::core::sift_rs_granule_ints,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_open: crate::f2::storage::granule::core::sift_rs_granule_open,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_open_part: crate::f2::storage::granule::core::sift_rs_granule_open_part,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_point_f8: crate::f2::storage::granule::core::sift_rs_granule_point_f8,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_point_ints: crate::f2::storage::granule::core::sift_rs_granule_point_ints,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_tids_head: crate::f2::storage::granule::core::sift_rs_granule_tids_head,
        #[cfg(feature = "host-pg")]
        sift_r3_cc_blob_ints: crate::f2::storage::granule::dec::exports::sift_r3_cc_blob_ints,
        #[cfg(feature = "host-pg")]
        sift_r3_chunk_dict: crate::f2::storage::granule::dec::exports::sift_r3_chunk_dict,
        #[cfg(feature = "host-pg")]
        sift_r3_chunk_exc_mask: crate::f2::storage::granule::dec::exports::sift_r3_chunk_exc_mask,
        #[cfg(feature = "host-pg")]
        sift_r3_chunk_f8: crate::f2::storage::granule::dec::exports::sift_r3_chunk_f8,
        #[cfg(feature = "host-pg")]
        sift_r3_chunk_f8_sel: crate::f2::storage::granule::dec::exports::sift_r3_chunk_f8_sel,
        #[cfg(feature = "host-pg")]
        sift_r3_chunk_ints: crate::f2::storage::granule::dec::exports::sift_r3_chunk_ints,
        #[cfg(feature = "host-pg")]
        sift_r3_chunk_nonnull_rows: crate::f2::storage::granule::dec::exports::sift_r3_chunk_nonnull_rows,
        #[cfg(feature = "host-pg")]
        sift_r3_chunk_open: crate::f2::storage::granule::dec::exports::sift_r3_chunk_open,
        #[cfg(feature = "host-pg")]
        sift_r3_chunk_strs_own: crate::f2::storage::granule::dec::exports::sift_r3_chunk_strs_own,
        #[cfg(feature = "host-pg")]
        sift_r3_chunk_validity_len: crate::f2::storage::granule::dec::exports::sift_r3_chunk_validity_len,
        #[cfg(feature = "host-pg")]
        sift_r3_granule_nonnull_rows: crate::f2::storage::granule::dec::exports::sift_r3_granule_nonnull_rows,
        #[cfg(feature = "host-pg")]
        sift_r3_chunk_put: crate::f2::storage::granule::enc::f8::sift_r3_chunk_put,
        #[cfg(feature = "host-pg")]
        sift_r3_put_cc_ints: crate::f2::storage::granule::enc::f8::sift_r3_put_cc_ints,
        #[cfg(feature = "host-pg")]
        sift_r3_dict_code: crate::f2::storage::granule::enc_str::dict::sift_r3_dict_code,
        #[cfg(feature = "host-pg")]
        sift_r3_dict_enc_build: crate::f2::storage::granule::enc_str::dict::sift_r3_dict_enc_build,
        #[cfg(feature = "host-pg")]
        sift_r3_cfilt_compile: crate::f2::storage::granule::filter::fsst::eval::sift_r3_cfilt_compile,
        #[cfg(feature = "host-pg")]
        sift_r3_dict_pred_prepare: crate::f2::storage::granule::filter::fsst::eval::sift_r3_dict_pred_prepare,
        #[cfg(feature = "host-pg")]
        sift_r3_fsst_pred_prepare: crate::f2::storage::granule::filter::fsst::eval::sift_r3_fsst_pred_prepare,
        #[cfg(feature = "host-pg")]
        sift_r3_granule_filter_compressed_live: crate::f2::storage::granule::filter::fsst::eval::sift_r3_granule_filter_compressed_live,
        #[cfg(feature = "host-pg")]
        sift_r3_granule_filter_compressed_live_ex: crate::f2::storage::granule::filter::fsst::eval::sift_r3_granule_filter_compressed_live_ex,
        #[cfg(feature = "host-pg")]
        sift_rs_fsst_chunk_offsets: crate::f2::storage::granule::fsst::sift_rs_fsst_chunk_offsets,
        #[cfg(feature = "host-pg")]
        sift_rs_fsst_chunk_open: crate::f2::storage::granule::fsst::sift_rs_fsst_chunk_open,
        #[cfg(feature = "host-pg")]
        sift_rs_fsst_chunk_range: crate::f2::storage::granule::fsst::sift_rs_fsst_chunk_range,
        #[cfg(feature = "host-pg")]
        sift_r3_part_write_joined: crate::f2::storage::granule::part::join::exports::sift_r3_part_write_joined,
        #[cfg(feature = "host-pg")]
        part_flags: crate::f2::storage::granule::part::part_flags,
        #[cfg(feature = "host-pg")]
        part_remote: crate::f2::storage::granule::part::part_remote,
        #[cfg(feature = "host-pg")]
        sift_r3_lazy_granule_load: crate::f2::storage::granule::part::read_exports::sift_r3_lazy_granule_load,
        #[cfg(feature = "host-pg")]
        sift_r3_lazy_granule_load_framed: crate::f2::storage::granule::part::read_exports::sift_r3_lazy_granule_load_framed,
        #[cfg(feature = "host-pg")]
        sift_r3_lazy_granule_open_batch: crate::f2::storage::granule::part::read_exports::sift_r3_lazy_granule_open_batch,
        #[cfg(feature = "host-pg")]
        sift_r3_lazy_granule_open_desc: crate::f2::storage::granule::part::read_exports::sift_r3_lazy_granule_open_desc,
        #[cfg(feature = "host-pg")]
        sift_r3_part_codec_dicts: crate::f2::storage::granule::part::read_exports::sift_r3_part_codec_dicts,
        #[cfg(feature = "host-pg")]
        sift_r3_part_dict_load: crate::f2::storage::granule::part::read_exports::sift_r3_part_dict_load,
        #[cfg(feature = "host-pg")]
        sift_r3_part_dict_strings: crate::f2::storage::granule::part::read_exports::sift_r3_part_dict_strings,
        #[cfg(feature = "host-pg")]
        sift_r3_part_dicts: crate::f2::storage::granule::part::read_exports::sift_r3_part_dicts,
        #[cfg(feature = "host-pg")]
        sift_r3_part_dicts_verify: crate::f2::storage::granule::part::read_exports::sift_r3_part_dicts_verify,
        #[cfg(feature = "host-pg")]
        sift_r3_part_granule_dir: crate::f2::storage::granule::part::read_exports::sift_r3_part_granule_dir,
        #[cfg(feature = "host-pg")]
        sift_r3_part_read_gdesc: crate::f2::storage::granule::part::read_exports::sift_r3_part_read_gdesc,
        #[cfg(feature = "host-pg")]
        sift_r3_part_read_granule_cols: crate::f2::storage::granule::part::read_exports::sift_r3_part_read_granule_cols,
        #[cfg(feature = "host-pg")]
        sift_r3_part_read_granule_into: crate::f2::storage::granule::part::read_exports::sift_r3_part_read_granule_into,
        #[cfg(feature = "host-pg")]
        sift_r3_part_read_nonnull_rows: crate::r3_f2_gp_ffi::granule_part_ffi::read_exports::sift_r3_part_read_nonnull_rows,
        #[cfg(feature = "host-pg")]
        sift_r3_part_read_tstride: crate::r3_f2_gp_ffi::granule_part_ffi::read_exports::sift_r3_part_read_tstride,
        #[cfg(feature = "host-pg")]
        sift_r3_part_read_vers: crate::r3_f2_gp_ffi::granule_part_ffi::read_exports::sift_r3_part_read_vers,
        #[cfg(feature = "host-pg")]
        sift_r3_part_read_tids: crate::f2::storage::granule::part::read_tids::sift_r3_part_read_tids,
        #[cfg(feature = "host-pg")]
        sift_r3_part_visit_tids: crate::f2::storage::granule::part::read_tids::sift_r3_part_visit_tids,
        #[cfg(feature = "host-pg")]
        sift_part_add_section: crate::f2::storage::granule::part::write::schema::sift_part_add_section,
        #[cfg(feature = "host-pg")]
        sift_r3_part_add_tstride_section: crate::f2::storage::granule::part::write::schema::sift_r3_part_add_tstride_section,
        #[cfg(feature = "host-pg")]
        sift_r3_part_write_rows: crate::f2::storage::granule::part::write::schema::sift_r3_part_write_rows,
        #[cfg(feature = "host-pg")]
        sift_r3_rows_granule_len: crate::f2::storage::granule::part::write::schema::sift_r3_rows_granule_len,
        #[cfg(feature = "host-pg")]
        rows_col_ids: crate::f2::storage::granule::part::write_abi::rows_col_ids,
        #[cfg(feature = "host-pg")]
        rows_ncol_ids: crate::f2::storage::granule::part::write_abi::rows_ncol_ids,
        #[cfg(feature = "host-pg")]
        sift_r3_part_rows_writer_append: crate::f2::storage::granule::part::write_stream::finish::sift_r3_part_rows_writer_append,
        #[cfg(feature = "host-pg")]
        sift_r3_part_rows_writer_finish: crate::f2::storage::granule::part::write_stream::finish::sift_r3_part_rows_writer_finish,
        #[cfg(feature = "host-pg")]
        sift_r3_part_rows_writer_open: crate::f2::storage::granule::part::write_stream::finish::sift_r3_part_rows_writer_open,
        #[cfg(feature = "host-pg")]
        sift_rs_promo_strs: crate::f2::storage::granule::promo::ext::sift_rs_promo_strs,
        #[cfg(feature = "host-pg")]
        sift_rs_promo_literal: crate::f2::storage::granule::promo::sift_rs_promo_literal,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_assemble_buf: crate::f2::storage::granule::put::sift_rs_granule_assemble_buf,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_chunk_off: crate::f2::storage::granule::put::sift_rs_granule_chunk_off,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_chunk_put_buf: crate::f2::storage::granule::put::sift_rs_granule_chunk_put_buf,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_encode: crate::f2::storage::granule::put::sift_rs_granule_encode,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_encode_buf: crate::f2::storage::granule::put::sift_rs_granule_encode_buf,
        #[cfg(feature = "host-pg")]
        sift_rs_range_zone_build: crate::f2::storage::granule::put::sift_rs_range_zone_build,
        #[cfg(feature = "host-pg")]
        sift_rs_range_zone_join: crate::f2::storage::granule::put::sift_rs_range_zone_join,
        #[cfg(feature = "host-pg")]
        sift_rs_range_zone_read: crate::f2::storage::granule::put::sift_rs_range_zone_read,
        #[cfg(feature = "host-pg")]
        sift_r3_cfstr_bits_live: crate::f2::storage::granule::str_simd::sift_r3_cfstr_bits_live,
        #[cfg(feature = "host-pg")]
        sift_r3_cfstr_bits_live_in: crate::f2::storage::granule::str_simd::sift_r3_cfstr_bits_live_in,
        #[cfg(feature = "host-pg")]
        sift_r3_cfstr_memo_strs_in: crate::f2::storage::granule::str_simd::sift_r3_cfstr_memo_strs_in,
        #[cfg(feature = "host-pg")]
        sift_r3_array_layout_from_lengths: crate::f2::storage::granule::vec::layout::sift_r3_array_layout_from_lengths,
        #[cfg(feature = "host-pg")]
        sift_r3_granule_array_layout_valid: crate::f2::storage::granule::vec::layout::sift_r3_granule_array_layout_valid,
        #[cfg(feature = "host-pg")]
        sift_r3_granule_decode_vec: crate::f2::storage::granule::vec::layout::sift_r3_granule_decode_vec,
        #[cfg(feature = "host-pg")]
        sift_r3_vec_cursor_decode: crate::f2::storage::granule::vec::layout::sift_r3_vec_cursor_decode,
        #[cfg(feature = "host-pg")]
        sift_r3_vec_cursor_key_present: crate::f2::storage::granule::vec::layout::sift_r3_vec_cursor_key_present,
        #[cfg(feature = "host-pg")]
        sift_r3_vec_cursor_open: crate::f2::storage::granule::vec::layout::sift_r3_vec_cursor_open,
        #[cfg(feature = "host-pg")]
        sift_r3_vec_cursor_open_key_present: crate::f2::storage::granule::vec::layout::sift_r3_vec_cursor_open_key_present,
        #[cfg(feature = "host-pg")]
        sift_r3_pin_dv_granule: crate::f2::storage::l0::gbuf::dv::sift_r3_pin_dv_granule,
        #[cfg(feature = "host-pg")]
        sift_part_page_block: crate::f2::storage::part::base::read::sift_part_page_block,
        #[cfg(feature = "host-pg")]
        sift_part_section: crate::f2::storage::part::base::read::sift_part_section,
        #[cfg(feature = "host-pg")]
        sift_part_slice_ranges: crate::f2::storage::part::base::read::sift_part_slice_ranges,
        #[cfg(feature = "host-pg")]
        sift_r3_part_read_ranges: crate::f2::storage::part::base::read::sift_r3_part_read_ranges,
        #[cfg(feature = "host-pg")]
        sift_r3_part_read_section: crate::f2::storage::part::base::read::sift_r3_part_read_section,
        #[cfg(feature = "host-pg")]
        sift_r3_wide_prefetch_pages: crate::r3_f2_gp_ffi::f2_part_ffi::sift_r3_wide_prefetch_pages,
        #[cfg(feature = "host-pg")]
        sift_rs_point_dir_build: crate::f2::storage::part::point_dir::sift_rs_point_dir_build,
        #[cfg(feature = "host-pg")]
        sift_vis_granule_class: crate::f2::storage::part::vis::sift_vis_granule_class,
        #[cfg(feature = "host-pg")]
        sift_vis_part_class: crate::f2::storage::part::vis::sift_vis_part_class,
        #[cfg(feature = "host-pg")]
        sift_r3_gpu_load_granule_view: crate::f2::storage::root::stor_pg::gpu_pg::sift_r3_gpu_load_granule_view,
    },
    f2_store: sift_pg_col::host::f2_store::F2StoreHost {
        #[cfg(feature = "host-pg")]
        sift_f2d_current_mcxt: crate::f2::storage::build::hooks_c::sift_f2d_current_mcxt,
        #[cfg(feature = "host-pg")]
        sift_f2d_mcxt_switch: crate::f2::storage::build::hooks_c::sift_f2d_mcxt_switch,
        sift_rs_cc_buf_free: crate::f2::storage::codec::core::sift_rs_cc_buf_free,
        #[cfg(feature = "host-pg")]
        sift_dyn_skip_may_match_i64: crate::f2::storage::codec::shred_dyn::sift_dyn_skip_may_match_i64,
        #[cfg(feature = "host-pg")]
        sift_dyn_skip_may_match_str: crate::f2::storage::codec::shred_dyn::sift_dyn_skip_may_match_str,
        #[cfg(feature = "host-pg")]
        sift_dyn_zone_may_match_i64: crate::f2::storage::codec::shred_dyn::sift_dyn_zone_may_match_i64,
        #[cfg(feature = "host-pg")]
        sift_rs_dyn_builder_add_jsonb_bytes: crate::f2::storage::codec::shred_dyn::sift_rs_dyn_builder_add_jsonb_bytes,
        #[cfg(feature = "host-pg")]
        sift_rs_dyn_builder_begin_row: crate::f2::storage::codec::shred_dyn::sift_rs_dyn_builder_begin_row,
        #[cfg(feature = "host-pg")]
        sift_rs_dyn_builder_create: crate::f2::storage::codec::shred_dyn::sift_rs_dyn_builder_create,
        #[cfg(feature = "host-pg")]
        sift_rs_dyn_builder_drop: crate::f2::storage::codec::shred_dyn::sift_rs_dyn_builder_drop,
        #[cfg(feature = "host-pg")]
        sift_rs_dyn_builder_end_row: crate::f2::storage::codec::shred_dyn::sift_rs_dyn_builder_end_row,
        #[cfg(feature = "host-pg")]
        sift_rs_dyn_builder_finish: crate::f2::storage::codec::shred_dyn::sift_rs_dyn_builder_finish,
        #[cfg(feature = "host-pg")]
        sift_rs_dyn_deserialize: crate::f2::storage::codec::shred_dyn::sift_rs_dyn_deserialize,
        #[cfg(feature = "host-pg")]
        sift_rs_dyn_find_subcol: crate::f2::storage::codec::shred_dyn::sift_rs_dyn_find_subcol,
        #[cfg(feature = "host-pg")]
        sift_rs_dyn_part_drop: crate::f2::storage::codec::shred_dyn::sift_rs_dyn_part_drop,
        #[cfg(feature = "host-pg")]
        sift_rs_dyn_part_stats: crate::f2::storage::codec::shred_dyn::sift_rs_dyn_part_stats,
        #[cfg(feature = "host-pg")]
        sift_rs_dyn_reconstruct_jsonb: crate::f2::storage::codec::shred_dyn::sift_rs_dyn_reconstruct_jsonb,
        #[cfg(feature = "host-pg")]
        sift_rs_dyn_serialize: crate::f2::storage::codec::shred_dyn::sift_rs_dyn_serialize,
        #[cfg(feature = "host-pg")]
        sift_rs_dyn_subcol_zone: crate::f2::storage::codec::shred_dyn::sift_rs_dyn_subcol_zone,
        find_member: crate::f2::storage::codec::shred_spec::find_member,
        sift_rs_shred_spec_parse: crate::f2::storage::codec::shred_spec::sift_rs_shred_spec_parse,
        #[cfg(feature = "host-pg")]
        pg_mcxt_delete: crate::f2::storage::common::pg_mcxt_delete,
        #[cfg(feature = "host-pg")]
        pg_mcxt_reset: crate::f2::storage::common::pg_mcxt_reset,
        #[cfg(feature = "host-pg")]
        sift_epoch_parse: crate::f2::storage::compact::epoch::sift_epoch_parse,
        #[cfg(feature = "host-pg")]
        sift_r3_dv_mask64: crate::f2::storage::l0::delvec::dv_exports::sift_r3_dv_mask64,
        #[cfg(feature = "host-pg")]
        sift_rs_uniq_filter_add_cols: crate::f2::storage::l0::gc_retire::sift_rs_uniq_filter_add_cols,
        #[cfg(feature = "host-pg")]
        sift_rs_uniq_filter_begin: crate::f2::storage::l0::gc_retire::sift_rs_uniq_filter_begin,
        #[cfg(feature = "host-pg")]
        sift_uniq_filter_finish: crate::f2::storage::l0::gc_retire::sift_uniq_filter_finish,
        #[cfg(feature = "host-pg")]
        sift_stage_has_pending: crate::f2::storage::l0::ops::stage::stage_exports::sift_stage_has_pending,
        sift_daymask_add_section: crate::f2::storage::meta::daymask::sift_daymask_add_section,
        sift_mstats_set_ndv_exact: crate::f2::storage::meta::mstats_build::sift_mstats_set_ndv_exact,
        #[cfg(feature = "host-pg")]
        resolve_identity: crate::f2::storage::root::journal::identity::resolve_identity,
        #[cfg(feature = "host-pg")]
        sift_r3_gpu_admit_part_pg: crate::f2::storage::root::stor_pg::gpu_pg::sift_r3_gpu_admit_part_pg,
        #[cfg(feature = "host-pg")]
        sift_r3_gpu_init_stringinfo: crate::f2::storage::root::stor_pg::gpu_pg::sift_r3_gpu_init_stringinfo,
        #[cfg(feature = "host-pg")]
        sift_r3_gpu_key_prune_begin: crate::f2::storage::root::stor_pg::gpu_pg::sift_r3_gpu_key_prune_begin,
        #[cfg(feature = "host-pg")]
        sift_r3_gpu_needs_heap_vet: crate::f2::storage::root::stor_pg::gpu_pg::sift_r3_gpu_needs_heap_vet,
        #[cfg(feature = "host-pg")]
        sift_r3_gpu_part_spans: crate::f2::storage::root::stor_pg::gpu_pg::sift_r3_gpu_part_spans,
        #[cfg(feature = "host-pg")]
        sift_r3_gpu_plan_begin_walk: crate::f2::storage::root::stor_pg::gpu_pg::sift_r3_gpu_plan_begin_walk,
        #[cfg(feature = "host-pg")]
        sift_r3_gpu_plan_cx_create: crate::f2::storage::root::stor_pg::gpu_pg::sift_r3_gpu_plan_cx_create,
        #[cfg(feature = "host-pg")]
        sift_r3_gpu_plan_desc_at: crate::f2::storage::root::stor_pg::gpu_pg::sift_r3_gpu_plan_desc_at,
        #[cfg(feature = "host-pg")]
        sift_r3_gpu_plan_part_begin: crate::f2::storage::root::stor_pg::gpu_pg::sift_r3_gpu_plan_part_begin,
        #[cfg(feature = "host-pg")]
        sift_r3_gpu_plan_part_end: crate::f2::storage::root::stor_pg::gpu_pg::sift_r3_gpu_plan_part_end,
        #[cfg(feature = "host-pg")]
        sift_r3_gpu_plan_walk_end: crate::f2::storage::root::stor_pg::gpu_pg::sift_r3_gpu_plan_walk_end,
        #[cfg(feature = "host-pg")]
        sift_r3_gpu_query_view: crate::f2::storage::root::stor_pg::gpu_pg::sift_r3_gpu_query_view,
        #[cfg(feature = "host-pg")]
        sift_r3_gpu_release_pin: crate::f2::storage::root::stor_pg::gpu_pg::sift_r3_gpu_release_pin,
        #[cfg(feature = "host-pg")]
        sift_f2d_prefetch_blocks_try: crate::f2::storage::root::stor_pg::hooks::sift_f2d_prefetch_blocks_try,
        #[cfg(feature = "host-pg")]
        sift_r3_kll_damage_data: crate::f2::storage::root::stor_pg::kll_pg::sift_r3_kll_damage_data,
        #[cfg(feature = "host-pg")]
        sift_r3_kll_parse_sketch_cols: crate::f2::storage::root::stor_pg::kll_pg::sift_r3_kll_parse_sketch_cols,
        #[cfg(feature = "host-pg")]
        sift_r3_kll_resolve_index_col: crate::f2::storage::root::stor_pg::kll_pg::sift_r3_kll_resolve_index_col,
        #[cfg(feature = "host-pg")]
        sift_r3_kll_sql_can_sketch: crate::f2::storage::root::stor_pg::kll_pg::sift_r3_kll_sql_can_sketch,
        #[cfg(feature = "host-pg")]
        sift_r3_kll_sql_exec_exact: crate::f2::storage::root::stor_pg::kll_pg::sift_r3_kll_sql_exec_exact,
        #[cfg(feature = "host-pg")]
        sift_r3_kll_sql_heap_qualname: crate::f2::storage::root::stor_pg::kll_pg::sift_r3_kll_sql_heap_qualname,
        #[cfg(feature = "host-pg")]
        sift_r3_kll_sql_index_sketch: crate::f2::storage::root::stor_pg::kll_pg::sift_r3_kll_sql_index_sketch,
        #[cfg(feature = "host-pg")]
        sift_r3_kll_sql_out_of_range: crate::f2::storage::root::stor_pg::kll_pg::sift_r3_kll_sql_out_of_range,
        #[cfg(feature = "host-pg")]
        sift_r3_kll_sql_quote_ident: crate::f2::storage::root::stor_pg::kll_pg::sift_r3_kll_sql_quote_ident,
        #[cfg(feature = "host-pg")]
        sift_r3_kll_sql_resolve_target: crate::f2::storage::root::stor_pg::kll_pg::sift_r3_kll_sql_resolve_target,
        #[cfg(feature = "host-pg")]
        sift_r3_kll_sql_type_mismatch: crate::f2::storage::root::stor_pg::kll_pg::sift_r3_kll_sql_type_mismatch,
    },
    sys: sift_pg_col::host::sys::SysHost {
        #[cfg(feature = "host-pg")]
        sift_cache_kind_at: crate::sys::crt::cachebudget_evict::sift_cache_kind_at,
        #[cfg(feature = "host-pg")]
        sift_cache_limit_bytes: crate::sys::crt::cachebudget_evict::sift_cache_limit_bytes,
        #[cfg(feature = "host-pg")]
        sift_cache_tick: crate::sys::crt::cachebudget_evict::sift_cache_tick,
        #[cfg(feature = "host-pg")]
        sift_rs_r3_cache_total_bytes: crate::sys::crt::cachebudget_evict::sift_rs_r3_cache_total_bytes,
        #[cfg(feature = "host-pg")]
        sift_extension_unlock: crate::sys::crt::errctx_extlock::sift_extension_unlock,
        #[cfg(feature = "host-pg")]
        sift_col_marks_paid: crate::sys::crt::reads::sift_col_marks_paid,
        #[cfg(feature = "host-pg")]
        sift_cwbuf_decoded: crate::sys::crt::reads::sift_cwbuf_decoded,
        #[cfg(feature = "host-pg")]
        sift_rs_srcfold_any_gated: crate::sys::crt::src_fold::sift_rs_srcfold_any_gated,
        #[cfg(feature = "host-pg")]
        sift_rs_srcfold_begin_batch: crate::sys::crt::src_fold::sift_rs_srcfold_begin_batch,
        #[cfg(feature = "host-pg")]
        sift_rs_srcfold_get_raise: crate::sys::crt::src_fold::sift_rs_srcfold_get_raise,
        #[cfg(feature = "host-pg")]
        sift_rs_srcfold_load_vecs: crate::sys::crt::src_fold::sift_rs_srcfold_load_vecs,
        #[cfg(feature = "host-pg")]
        sift_rs_srcfold_merge_gran: crate::sys::crt::src_fold::sift_rs_srcfold_merge_gran,
        #[cfg(feature = "host-pg")]
        sift_rs_srcfold_reset_seen: crate::sys::crt::src_fold::sift_rs_srcfold_reset_seen,
        #[cfg(feature = "host-pg")]
        sift_rs_srcfold_set_flags: crate::sys::crt::src_fold::sift_rs_srcfold_set_flags,
        #[cfg(feature = "host-pg")]
        sift_rs_srcfold_state_drop: crate::sys::crt::src_fold::sift_rs_srcfold_state_drop,
        #[cfg(feature = "host-pg")]
        sift_rs_srcfold_state_new: crate::sys::crt::src_fold::sift_rs_srcfold_state_new,
        #[cfg(feature = "host-pg")]
        sift_rs_srcfold_take_raises: crate::sys::crt::src_fold::sift_rs_srcfold_take_raises,
        #[cfg(feature = "host-pg")]
        sift_dsm_list: crate::sys::csys::dsmreg_entry::sift_dsm_list,
        #[cfg(all(feature = "host-pg", feature = "testing"))]
        sift_cdict_cache_bytes: crate::sys::root::col::dictcache_api::sift_cdict_cache_bytes,
        #[cfg(feature = "host-pg")]
        sift_cseg_dict_peek: crate::sys::root::col::dictcache_api::sift_cseg_dict_peek,
        #[cfg(feature = "host-pg")]
        sift_rs_cseg_dict_keep: crate::sys::root::col::dictcache_api::sift_rs_cseg_dict_keep,
        #[cfg(feature = "host-pg")]
        sift_col_present_attrs: crate::sys::root::col::jsonb::sift_col_present_attrs,
        #[cfg(feature = "host-pg")]
        sift_col_shred_drop_present: crate::sys::root::col::jsonb::sift_col_shred_drop_present,
        #[cfg(feature = "host-pg")]
        sift_col_shred_keeps_image: crate::sys::root::col::jsonb::sift_col_shred_keeps_image,
        #[cfg(feature = "host-pg")]
        sift_col_shred_leaf: crate::sys::root::col::jsonb::sift_col_shred_leaf,
        #[cfg(feature = "host-pg")]
        sift_col_shred_nleaves: crate::sys::root::col::jsonb::sift_col_shred_nleaves,
        #[cfg(feature = "host-pg")]
        sift_col_shred_set_base: crate::sys::root::col::jsonb::sift_col_shred_set_base,
        #[cfg(feature = "host-pg")]
        sift_col_shred_strip_image_marks: crate::sys::root::col::jsonb::sift_col_shred_strip_image_marks,
        #[cfg(feature = "host-pg")]
        sift_rs_col_shred_add_present: crate::sys::root::col::jsonb::sift_rs_col_shred_add_present,
        #[cfg(feature = "host-pg")]
        sift_rs_col_shred_create_for: crate::sys::root::col::jsonb::sift_rs_col_shred_create_for,
        #[cfg(feature = "host-pg")]
        sift_rs_col_shred_index_paths: crate::sys::root::col::jsonb::sift_rs_col_shred_index_paths,
        #[cfg(feature = "host-pg")]
        sift_rs_col_shred_row_rc: crate::sys::root::col::jsonb::sift_rs_col_shred_row_rc,
        #[cfg(feature = "host-pg")]
        sift_rs_names_before_clear: crate::sys::root::col::names::sift_rs_names_before_clear,
        #[cfg(feature = "host-pg")]
        sift_rs_names_before_get: crate::sys::root::col::names::sift_rs_names_before_get,
        #[cfg(feature = "host-pg")]
        sift_rs_names_before_set: crate::sys::root::col::names::sift_rs_names_before_set,
        #[cfg(feature = "host-pg")]
        sift_rs_names_is_following: crate::sys::root::col::names::sift_rs_names_is_following,
        #[cfg(feature = "host-pg")]
        sift_rs_names_set_following: crate::sys::root::col::names::sift_rs_names_set_following,
        #[cfg(feature = "host-pg")]
        sift_rs_names_splice_expr: crate::sys::root::col::names::sift_rs_names_splice_expr,
        #[cfg(feature = "host-pg")]
        sift_names_list_option: crate::sys::root::col::names_text::sift_names_list_option,
        #[cfg(feature = "host-pg")]
        sift_names_renamed_option: crate::sys::root::col::names_text::sift_names_renamed_option,
        #[cfg(feature = "host-pg")]
        sift_names_renamed_options: crate::sys::root::col::names_text::sift_names_renamed_options,
        #[cfg(feature = "host-pg")]
        sift_rs_names_rewrite_option_for_am: crate::sys::root::col::names_text::sift_rs_names_rewrite_option_for_am,
        #[cfg(feature = "host-pg")]
        sift_col_range_span: crate::sys::root::col::shape::sift_col_range_span,
        #[cfg(feature = "host-pg")]
        sift_col_att_leaves: crate::sys::root::col::types::sift_col_att_leaves,
        #[cfg(feature = "host-pg")]
        sift_col_numeric_key_exact: crate::sys::root::col::types::sift_col_numeric_key_exact,
        #[cfg(feature = "host-pg")]
        sift_col_type_of_oid: crate::sys::root::col::types::sift_col_type_of_oid,
        sift_shred_spec_parse: crate::sys::runtime::codec_bridge_worker::sift_shred_spec_parse,
    },
    table: sift_pg_col::host::table::TableHost {
        #[cfg(feature = "host-pg")]
        sift_rs_col_key_cut_strip: crate::table::am::col_opts::sift_rs_col_key_cut_strip,
        #[cfg(feature = "host-pg")]
        sift_rs_col_paths_strip: crate::table::am::col_opts::sift_rs_col_paths_strip,
        #[cfg(feature = "host-pg")]
        sift_rs_col_sketch_validate: crate::table::am::col_opts::sift_rs_col_sketch_validate,
        #[cfg(feature = "host-pg")]
        sift_rs_col_sql_requires_maintain: crate::table::am::col_opts::sift_rs_col_sql_requires_maintain,
        #[cfg(feature = "host-pg")]
        sift_rs_key_order_parse: crate::table::am::col_opts::sift_rs_key_order_parse,
        #[cfg(feature = "host-pg")]
        sift_skip_index_syntax: crate::table::am::col_opts::sift_skip_index_syntax,
        sift_rs_cschema_create: crate::table::col::api::sift_rs_cschema_create,
        sift_cdict_create: crate::table::col::dict::sift_cdict_create,
        sift_cdict_find: crate::table::col::dict::sift_cdict_find,
        sift_rs_cdict_intern: crate::table::col::dict::sift_rs_cdict_intern,
        sift_cdict_str: crate::table::col::dict_order::sift_cdict_str,
        sift_cgord_layout_parse: crate::table::col::gorder_meta::sift_cgord_layout_parse,
        sift_cpoint_syntax: crate::table::col::point::sift_cpoint_syntax,
        sift_crun_syntax: crate::table::col::runs::sift_crun_syntax,
        sift_cset_keys_syntax: crate::table::col::setsum::sift_cset_keys_syntax,
        #[cfg(feature = "host-pg")]
        sift_col_repack_index_oid: crate::table::col_am::conn::sift_col_repack_index_oid,
        #[cfg(feature = "host-pg")]
        sift_rs_conn_parents: crate::table::col_am::conn::sift_rs_conn_parents,
        #[cfg(feature = "host-pg")]
        sift_rs_conn_route_alter: crate::table::col_am::conn::sift_rs_conn_route_alter,
        #[cfg(feature = "host-pg")]
        sift_rs_conn_route_check_parents: crate::table::col_am::conn::sift_rs_conn_route_check_parents,
        #[cfg(feature = "host-pg")]
        sift_rs_conn_route_format1: crate::table::col_am::conn::sift_rs_conn_route_format1,
        #[cfg(feature = "host-pg")]
        sift_rs_conn_route_serving: crate::table::col_am::conn::sift_rs_conn_route_serving,
        #[cfg(feature = "host-pg")]
        sift_rs_conn_serving_index: crate::table::col_am::conn::sift_rs_conn_serving_index,
        #[cfg(feature = "host-pg")]
        sift_rs_jrnl_changed: crate::table::col_am::conn::sift_rs_jrnl_changed,
        #[cfg(feature = "host-pg")]
        sift_rs_jrnl_covers_rows: crate::table::col_am::conn::sift_rs_jrnl_covers_rows,
        #[cfg(feature = "host-pg")]
        sift_rs_jrnl_inserted_rows: crate::table::col_am::conn::sift_rs_jrnl_inserted_rows,
        #[cfg(feature = "host-pg")]
        sift_rs_jrnl_on: crate::table::col_am::conn::sift_rs_jrnl_on,
        #[cfg(feature = "host-pg")]
        sift_rs_jrnl_take: crate::table::col_am::conn::sift_rs_jrnl_take,
        #[cfg(feature = "host-pg")]
        sift_rs_jrnl_unchanged: crate::table::col_am::conn::sift_rs_jrnl_unchanged,
        #[cfg(feature = "host-pg")]
        sift_rs_jrnl_vouches: crate::table::col_am::conn::sift_rs_jrnl_vouches,
        #[cfg(feature = "host-pg")]
        sift_rs_scope_journal_read_stamp: crate::table::col_am::conn::sift_rs_scope_journal_read_stamp,
        #[cfg(feature = "host-pg")]
        sift_rs_col_build_lock: crate::table::col_am::lock::sift_rs_col_build_lock,
        #[cfg(feature = "host-pg")]
        sift_rs_col_drain_writers: crate::table::col_am::lock::sift_rs_col_drain_writers,
        #[cfg(feature = "host-pg")]
        sift_rs_col_prepare_connect: crate::table::col_am::lock::sift_rs_col_prepare_connect,
        #[cfg(feature = "host-pg")]
        sift_rs_col_am_return_walk: crate::table::col_am::options::sift_rs_col_am_return_walk,
        #[cfg(feature = "host-pg")]
        sift_rs_col_amoptions: crate::table::col_am::options::sift_rs_col_amoptions,
        #[cfg(feature = "host-pg")]
        sift_rs_col_option_error: crate::table::col_am::options::sift_rs_col_option_error,
        #[cfg(feature = "host-pg")]
        sift_rs_col_validate_opt: crate::table::col_am::options::sift_rs_col_validate_opt,
        #[cfg(feature = "host-pg")]
        sift_rs_col_warn_f2_build_relopts: crate::table::col_am::options::sift_rs_col_warn_f2_build_relopts,
        #[cfg(feature = "host-pg")]
        sift_rs_col_warn_f2_deprecated_relopts: crate::table::col_am::options::sift_rs_col_warn_f2_deprecated_relopts,
        #[cfg(feature = "host-pg")]
        sift_rs_col_eq_pred: crate::table::col_am::preds::sift_rs_col_eq_pred,
        #[cfg(feature = "host-pg")]
        sift_rs_col_handed_sel: crate::table::col_am::preds::sift_rs_col_handed_sel,
        #[cfg(feature = "host-pg")]
        sift_rs_col_key_preds: crate::table::col_am::preds::sift_rs_col_key_preds,
        #[cfg(feature = "host-pg")]
        sift_rs_col_key_value: crate::table::col_am::preds::sift_rs_col_key_value,
        #[cfg(feature = "host-pg")]
        sift_rs_col_or_consts: crate::table::col_am::preds::sift_rs_col_or_consts,
        #[cfg(feature = "host-pg")]
        sift_rs_col_xtime_bound: crate::table::col_am::preds::sift_rs_col_xtime_bound,
        #[cfg(feature = "host-pg")]
        sift_rs_col_build_rel: crate::table::col_am::rel::sift_rs_col_build_rel,
        #[cfg(feature = "host-pg")]
        sift_rs_col_oid_format: crate::table::col_am::rel::sift_rs_col_oid_format,
        #[cfg(feature = "host-pg")]
        sift_rs_col_plan_cache_memo: crate::table::col_am::rel::sift_rs_col_plan_cache_memo,
        #[cfg(feature = "host-pg")]
        sift_rs_col_plan_end: crate::table::col_am::rel::sift_rs_col_plan_end,
        #[cfg(feature = "host-pg")]
        sift_rs_col_plan_memo: crate::table::col_am::rel::sift_rs_col_plan_memo,
        #[cfg(feature = "host-pg")]
        sift_rs_col_plan_rel: crate::table::col_am::rel::sift_rs_col_plan_rel,
        #[cfg(feature = "host-pg")]
        sift_rs_col_rekey: crate::table::col_am::rel::sift_rs_col_rekey,
        #[cfg(feature = "host-pg")]
        sift_rs_col_flush_held: crate::table::col_am::router::sift_rs_col_flush_held,
        #[cfg(feature = "host-pg")]
        sift_rs_col_ops_for_build: crate::table::col_am::router::sift_rs_col_ops_for_build,
        #[cfg(feature = "host-pg")]
        sift_rs_col_ops_of_major: crate::table::col_am::router::sift_rs_col_ops_of_major,
        #[cfg(feature = "host-pg")]
        sift_rs_col_route_ambeginscan: crate::table::col_am::router::sift_rs_col_route_ambeginscan,
        #[cfg(feature = "host-pg")]
        sift_rs_col_route_ambuild: crate::table::col_am::router::sift_rs_col_route_ambuild,
        #[cfg(feature = "host-pg")]
        sift_rs_col_route_ambuildempty: crate::table::col_am::router::sift_rs_col_route_ambuildempty,
        #[cfg(feature = "host-pg")]
        sift_rs_col_route_ambuildphasename: crate::table::col_am::router::sift_rs_col_route_ambuildphasename,
        #[cfg(feature = "host-pg")]
        sift_rs_col_route_ambulkdelete: crate::table::col_am::router::sift_rs_col_route_ambulkdelete,
        #[cfg(feature = "host-pg")]
        sift_rs_col_route_amcanreturn: crate::table::col_am::router::sift_rs_col_route_amcanreturn,
        #[cfg(feature = "host-pg")]
        sift_rs_col_route_amcostestimate: crate::table::col_am::router::sift_rs_col_route_amcostestimate,
        #[cfg(feature = "host-pg")]
        sift_rs_col_route_aminsert: crate::table::col_am::router::sift_rs_col_route_aminsert,
        #[cfg(feature = "host-pg")]
        sift_rs_col_route_amvacuumcleanup: crate::table::col_am::router::sift_rs_col_route_amvacuumcleanup,
        #[cfg(feature = "host-pg")]
        sift_r3_raise_err_try: crate::table::common::sift_r3_raise_err_try,
        #[cfg(feature = "host-pg")]
        sift_rs_row_pack_build: crate::table::row::pack::sift_rs_row_pack_build,
    },
};
