mod f1;
mod f2;
#[cfg(feature = "host-pg")]
mod gran_port;
#[cfg(feature = "host-pg")]
mod scope_pg;
#[cfg(all(feature = "host-pg", feature = "testing"))]
mod test_host;

pub(crate) static COL_HOST: sift_pg_col::host::ColHost = sift_pg_col::host::ColHost {
    agg: sift_pg_col::host::agg::AggHost {
        #[cfg(feature = "host-pg")]
        sift_pf_batch: sift_pg_agg_exec::f2::prefetch::sift_pf_batch,
        #[cfg(feature = "host-pg")]
        sift_pf_free: sift_pg_agg_exec::f2::prefetch::sift_pf_free,
        #[cfg(feature = "host-pg")]
        sift_pf_plan: sift_pg_agg_exec::f2::prefetch::sift_pf_plan,
        #[cfg(feature = "host-pg")]
        sift_index_quarantined: sift_pg_agg_plan_cold::plan::maint::entry::sift_index_quarantined,
        #[cfg(feature = "host-pg")]
        sift_quarantine_skips: sift_pg_agg_plan_cold::plan::maint::entry::sift_quarantine_skips,
        #[cfg(feature = "host-pg")]
        sift_quarantine_cost: sift_pg_agg_plan_cold::plan::maint::entry::sift_quarantine_cost,
        #[cfg(feature = "host-pg")]
        sift_member_hash: sift_pg_agg_plan::plan::scope::keymap::sift_member_hash,
        #[cfg(feature = "host-pg")]
        sift_srcfold_joins_none: sift_pg_agg_plan::plan::host::srcfold::sift_srcfold_joins_none,
        #[cfg(feature = "host-pg")]
        sift_srcfold_nsets: sift_pg_agg_plan::plan::host::srcfold::sift_srcfold_nsets,
        #[cfg(feature = "host-pg")]
        sift_srcfold_nranges: sift_pg_agg_plan::plan::host::srcfold::sift_srcfold_nranges,
        #[cfg(feature = "host-pg")]
        sift_cm_fold_arm: sift_pg_agg_plan::plan::host::srcfold::sift_cm_fold_arm,
        #[cfg(feature = "host-pg")]
        sift_cm_fold_arm_count: sift_pg_agg_plan::plan::host::srcfold::sift_cm_fold_arm_count,
        #[cfg(feature = "host-pg")]
        sift_cm_fold_batch: sift_pg_agg_plan::plan::host::srcfold::sift_cm_fold_batch,
        #[cfg(feature = "host-pg")]
        sift_cm_fold_bind: sift_pg_agg_plan::plan::host::srcfold::sift_cm_fold_bind,
        #[cfg(feature = "host-pg")]
        sift_cm_fold_union_rows: sift_pg_agg_plan::plan::host::srcfold::sift_cm_fold_union_rows,
        #[cfg(feature = "host-pg")]
        sift_cm_fold_refuse_nan: sift_pg_agg_plan::plan::host::srcfold::sift_cm_fold_refuse_nan,
        #[cfg(feature = "host-pg")]
        sift_cm_fold_chunk: sift_pg_agg_plan::plan::host::srcfold::sift_cm_fold_chunk,
        #[cfg(feature = "host-pg")]
        sift_cm_fold_close: sift_pg_agg_plan::plan::host::srcfold::sift_cm_fold_close,
        #[cfg(feature = "host-pg")]
        sift_cm_fold_columns: sift_pg_agg_plan::plan::host::srcfold::sift_cm_fold_columns,
        #[cfg(feature = "host-pg")]
        sift_cm_fold_count: sift_pg_agg_plan::plan::host::srcfold::sift_cm_fold_count,
        #[cfg(feature = "host-pg")]
        sift_cm_fold_counts: sift_pg_agg_plan::plan::host::srcfold::sift_cm_fold_counts,
        #[cfg(feature = "host-pg")]
        sift_cm_fold_create: sift_pg_agg_plan::plan::host::srcfold::sift_cm_fold_create,
        #[cfg(feature = "host-pg")]
        sift_cm_fold_derive: sift_pg_agg_plan::plan::host::srcfold::sift_cm_fold_derive,
        #[cfg(feature = "host-pg")]
        sift_cm_fold_drain: sift_pg_agg_plan::plan::host::srcfold::sift_cm_fold_drain,
        #[cfg(feature = "host-pg")]
        sift_cm_fold_drain_info: sift_pg_agg_plan::plan::host::srcfold::sift_cm_fold_drain_info,
        #[cfg(feature = "host-pg")]
        sift_cm_fold_emit: sift_pg_agg_plan::plan::host::srcfold::sift_cm_fold_emit,
        #[cfg(feature = "host-pg")]
        sift_cm_fold_filter: sift_pg_agg_plan::plan::host::srcfold::sift_cm_fold_filter,
        #[cfg(feature = "host-pg")]
        sift_cm_fold_finish: sift_pg_agg_plan::plan::host::srcfold::sift_cm_fold_finish,
        #[cfg(feature = "host-pg")]
        sift_cm_fold_gate: sift_pg_agg_plan::plan::host::srcfold::sift_cm_fold_gate,
        #[cfg(feature = "host-pg")]
        sift_cm_fold_gates: sift_pg_agg_plan::plan::host::srcfold::sift_cm_fold_gates,
        #[cfg(feature = "host-pg")]
        sift_cm_fold_heap_quals: sift_pg_agg_plan::plan::host::srcfold::sift_cm_fold_heap_quals,
        #[cfg(feature = "host-pg")]
        sift_cm_fold_open: sift_pg_agg_plan::plan::host::srcfold::sift_cm_fold_open,
        #[cfg(feature = "host-pg")]
        sift_cm_fold_prefix: sift_pg_agg_plan::plan::host::srcfold::sift_cm_fold_prefix,
        #[cfg(feature = "host-pg")]
        sift_cm_fold_scan_end: sift_pg_agg_plan::plan::host::srcfold::sift_cm_fold_scan_end,
        #[cfg(feature = "host-pg")]
        sift_cm_fold_scan_quals: sift_pg_agg_plan::plan::host::srcfold::sift_cm_fold_scan_quals,
        #[cfg(feature = "host-pg")]
        sift_cm_fold_state: sift_pg_agg_plan::plan::host::srcfold::sift_cm_fold_state,
        #[cfg(feature = "host-pg")]
        sift_cm_fold_uncast: sift_pg_agg_plan::plan::host::srcfold::sift_cm_fold_uncast,
        #[cfg(feature = "host-pg")]
        sift_cm_fold_update_stats: sift_pg_agg_plan::plan::host::srcfold::sift_cm_fold_update_stats,
        #[cfg(feature = "host-pg")]
        sift_cm_fold_vectors: sift_pg_agg_plan::plan::host::srcfold::sift_cm_fold_vectors,
    },
    f1: f1::COL_F1,
    f2: f2::COL_F2,
    f2_part: f2::F2_PART,
    f2_store: f2::F2_STORE,
    #[cfg(feature = "host-pg")]
    gran_port: gran_port::GRAN_PORT,
    #[cfg(feature = "host-pg")]
    scope_pg: scope_pg::SCOPE_PG,
    #[cfg(not(feature = "host-pg"))]
    scope_pg: sift_pg_col::host::scope_pg::ScopePgHost {},
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    test: test_host::COL_TEST,
    sys: sift_pg_col::host::sys::SysHost {
        #[cfg(feature = "host-pg")]
        sift_cache_kind_at: sift_pg_runtime::crt::cachebudget_evict::sift_cache_kind_at,
        #[cfg(feature = "host-pg")]
        sift_cache_limit_bytes: sift_pg_runtime::crt::cachebudget_evict::sift_cache_limit_bytes,
        #[cfg(feature = "host-pg")]
        sift_cache_tick: sift_pg_runtime::crt::cachebudget_evict::sift_cache_tick,
        #[cfg(feature = "host-pg")]
        sift_rs_r3_cache_total_bytes: sift_pg_runtime::crt::cachebudget_evict::sift_rs_r3_cache_total_bytes,
        #[cfg(feature = "host-pg")]
        sift_extension_unlock: sift_pg_runtime::crt::errctx_extlock::sift_extension_unlock,
        #[cfg(feature = "host-pg")]
        sift_col_marks_paid: sift_pg_runtime::crt::reads::sift_col_marks_paid,
        #[cfg(feature = "host-pg")]
        sift_cwbuf_decoded: sift_pg_runtime::crt::reads::sift_cwbuf_decoded,
        #[cfg(feature = "host-pg")]
        listed_table: sift_pg_runtime::csys::shm_dsmreg::listed_table,
        #[cfg(all(feature = "host-pg", feature = "testing"))]
        sift_cdict_cache_bytes: sift_pg_runtime::root::col::dictcache_api::sift_cdict_cache_bytes,
        #[cfg(feature = "host-pg")]
        sift_cseg_dict_peek: sift_pg_runtime::root::col::dictcache_api::sift_cseg_dict_peek,
        #[cfg(feature = "host-pg")]
        sift_rs_cseg_dict_keep: sift_pg_runtime::root::col::dictcache_api::sift_rs_cseg_dict_keep,
        #[cfg(feature = "host-pg")]
        sift_col_present_attrs: sift_pg_runtime::root::col::jsonb::sift_col_present_attrs,
        #[cfg(feature = "host-pg")]
        sift_col_shred_drop_present: sift_pg_runtime::root::col::jsonb::sift_col_shred_drop_present,
        #[cfg(feature = "host-pg")]
        sift_col_shred_keeps_image: sift_pg_runtime::root::col::jsonb::sift_col_shred_keeps_image,
        #[cfg(feature = "host-pg")]
        sift_col_shred_leaf: sift_pg_runtime::root::col::jsonb::sift_col_shred_leaf,
        #[cfg(feature = "host-pg")]
        sift_col_shred_nleaves: sift_pg_runtime::root::col::jsonb::sift_col_shred_nleaves,
        #[cfg(feature = "host-pg")]
        sift_col_shred_set_base: sift_pg_runtime::root::col::jsonb::sift_col_shred_set_base,
        #[cfg(feature = "host-pg")]
        sift_col_shred_strip_image_marks: sift_pg_runtime::root::col::jsonb::sift_col_shred_strip_image_marks,
        #[cfg(feature = "host-pg")]
        sift_rs_col_shred_add_present: sift_pg_runtime::root::col::jsonb::sift_rs_col_shred_add_present,
        #[cfg(feature = "host-pg")]
        sift_rs_col_shred_create_for: sift_pg_runtime::root::col::jsonb::sift_rs_col_shred_create_for,
        #[cfg(feature = "host-pg")]
        sift_rs_col_shred_index_paths: sift_pg_runtime::root::col::jsonb::sift_rs_col_shred_index_paths,
        #[cfg(feature = "host-pg")]
        sift_rs_col_shred_row_rc: sift_pg_runtime::root::col::jsonb::sift_rs_col_shred_row_rc,
        #[cfg(feature = "host-pg")]
        sift_rs_names_before_clear: sift_pg_runtime::root::col::names::sift_rs_names_before_clear,
        #[cfg(feature = "host-pg")]
        sift_rs_names_before_get: sift_pg_runtime::root::col::names::sift_rs_names_before_get,
        #[cfg(feature = "host-pg")]
        sift_rs_names_before_set: sift_pg_runtime::root::col::names::sift_rs_names_before_set,
        #[cfg(feature = "host-pg")]
        sift_rs_names_is_following: sift_pg_runtime::root::col::names::sift_rs_names_is_following,
        #[cfg(feature = "host-pg")]
        sift_rs_names_splice_expr: sift_pg_runtime::root::col::names::sift_rs_names_splice_expr,
        #[cfg(feature = "host-pg")]
        sift_names_list_option: sift_pg_runtime::root::col::names_text::sift_names_list_option,
        #[cfg(feature = "host-pg")]
        sift_names_renamed_option: sift_pg_runtime::root::col::names_text::sift_names_renamed_option,
        #[cfg(feature = "host-pg")]
        sift_names_renamed_options: sift_pg_runtime::root::col::names_text::sift_names_renamed_options,
        #[cfg(feature = "host-pg")]
        sift_rs_names_rewrite_option_for_am:
            sift_pg_runtime::root::col::names_text::sift_rs_names_rewrite_option_for_am,
        #[cfg(feature = "host-pg")]
        sift_col_range_span: sift_pg_runtime::root::col::shape::sift_col_range_span,
        #[cfg(feature = "host-pg")]
        sift_col_att_leaves: sift_pg_runtime::root::col::types::sift_col_att_leaves,
        #[cfg(feature = "host-pg")]
        sift_col_numeric_key_exact: sift_pg_runtime::root::col::types::sift_col_numeric_key_exact,
        #[cfg(feature = "host-pg")]
        sift_col_type_of_oid: sift_pg_runtime::root::col::types::sift_col_type_of_oid,
        #[cfg(feature = "host-pg")]
        sift_meta_peek_format: |rel| unsafe {
            let p = sift_pg_runtime::crt::host::io_meta::sift_meta_peek_format(rel);
            (p.status, p.major, p.flags)
        },
        #[cfg(feature = "host-pg")]
        sift_lane_alter_refuse: crate::f1::lane::write::sift_lane_alter_refuse,
        #[cfg(feature = "host-pg")]
        sift_conn_relation_oid: |hoid, schema, name, lock, missing_ok| unsafe {
            let Some(name) = sift_pg_base::pg::borrow::PgRef::from_raw(name.cast_mut()) else {
                return 0;
            };
            crate::f1::conn::pg::cpg::sift_conn_relation_oid(
                hoid,
                sift_pg_base::pg::borrow::PgRef::from_raw(schema.cast_mut()),
                name,
                lock,
                missing_ok,
            )
        },
        #[cfg(feature = "host-pg")]
        sift_api_am_of: sift_pg_runtime::csys::sql_api::sift_api_am_of,
        #[cfg(feature = "host-pg")]
        sift_api_am_name: sift_pg_runtime::csys::sql_api::sift_api_am_name,
        #[cfg(feature = "host-pg")]
        sift_undepend: sift_pg_runtime::crt::catalog_callbacks::sift_undepend,
        #[cfg(feature = "host-pg")]
        sift_col_track_delete_trigger: crate::f1::track::orphan_worker::sift_col_track_delete_trigger,
        #[cfg(feature = "host-pg")]
        sift_check_alter_table_deps: |stmt, relid, mode| unsafe {
            crate::table::am::utility_pg::sift_check_alter_table_deps(
                sift_pg_base::pg::borrow::PgRef::from_raw(stmt.cast()),
                relid,
                mode,
            );
        },
        #[cfg(feature = "host-pg")]
        sift_derived_capture_identity: |heap, index, bh, sh| unsafe {
            crate::f2::preagg::derived::maintenance::sift_derived_capture_identity(&*heap, &*index, &mut *bh, &mut *sh)
        },
        #[cfg(feature = "host-pg")]
        sift_derived_rekey: |heap, index, bh, sh| unsafe {
            crate::f2::preagg::derived::maintenance::sift_derived_rekey(&*heap, &*index, bh, sh)
        },
        #[cfg(feature = "host-pg")]
        sift_rs_names_set_following: sift_pg_runtime::root::col::names::sift_rs_names_set_following,
        #[cfg(feature = "host-pg")]
        sift_cat_update: |cat, tup| unsafe {
            sift_pg_runtime::crt::catalog_callbacks::sift_cat_update(cat.cast(), tup.cast())
        },
        #[cfg(feature = "host-pg")]
        sift_rs_col_like_handed_pattern: |pat, len, infix, out_pat, kind_out, err| unsafe {
            crate::table::col_am::preds::sift_rs_col_like_handed_pattern(
                sift_pg_base::pg::borrow::PgRef::from_raw(pat.cast_mut()),
                len,
                infix,
                out_pat.as_mut(),
                kind_out.as_mut(),
                err.as_mut(),
            )
        },
        #[cfg(feature = "host-pg")]
        sift_errctx_push_diagnostic: |ctx, relid| unsafe {
            sift_pg_runtime::crt::errctx_extlock::sift_errctx_push_diagnostic(ctx.cast(), relid);
        },
        #[cfg(feature = "host-pg")]
        sift_errctx_pop: |ctx| unsafe {
            sift_pg_runtime::crt::errctx_extlock::sift_errctx_pop(ctx.cast());
        },
        sift_require_stats_reader: sift_pg_runtime::crt::host::sql_inspect::sift_require_stats_reader,
        #[cfg(feature = "host-pg")]
        sift_rel_label: sift_pg_runtime::crt::catalog_callbacks::sift_rel_label,
        #[cfg(feature = "host-pg")]
        sift_relopt_alias_notice: sift_pg_runtime::crt::catalog_callbacks::sift_relopt_alias_notice,
        #[cfg(feature = "host-pg")]
        sift_relopt_removed_notice: sift_pg_runtime::crt::catalog_callbacks::sift_relopt_removed_notice,
        sift_shred_spec_parse: sift_pg_runtime::runtime::codec_bridge_worker::sift_shred_spec_parse,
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
        sift_cgord_layout_parse: crate::table::col::gorder::meta::sift_cgord_layout_parse,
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
        sift_rs_jrnl_changed: |heap, index, stamp, snap, cap, heap_rows, out_keys, out_why| {
            crate::table::col_am::conn::sift_rs_jrnl_changed(crate::table::col_am::conn::SiftRsJrnlChangedArgs {
                heap: heap.as_ptr(),
                index: index.as_ptr(),
                stamp,
                snap: snap.map_or(core::ptr::null_mut(), sift_abi::HostSnap::as_ptr),
                cap,
                heap_rows,
                out_keys,
                out_why,
            })
        },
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
        sift_rs_col_am_return_walk: |a0, a1, a2, a3, a4| unsafe {
            crate::table::col_am::options::sift_rs_col_am_return_walk(a0, a1, a2.cast(), a3, a4)
        },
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
        sift_rs_col_handed_sel: |a0, a1, a2, a3, a4| unsafe {
            crate::table::col_am::preds::sift_rs_col_handed_sel(a0.cast(), a1.cast(), a2, a3, a4)
        },
        #[cfg(feature = "host-pg")]
        sift_rs_col_key_preds: crate::table::col_am::preds::sift_rs_col_key_preds,
        #[cfg(feature = "host-pg")]
        sift_rs_col_key_value: crate::table::col_am::preds::sift_rs_col_key_value,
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
        sift_rs_col_route_ambuild: |a0, a1, a2, a3| unsafe {
            crate::table::col_am::router::sift_rs_col_route_ambuild(a0, a1, a2.cast(), a3)
        },
        #[cfg(feature = "host-pg")]
        sift_rs_col_route_ambuildempty: crate::table::col_am::router::sift_rs_col_route_ambuildempty,
        #[cfg(feature = "host-pg")]
        sift_rs_col_route_ambuildphasename: crate::table::col_am::router::sift_rs_col_route_ambuildphasename,
        #[cfg(feature = "host-pg")]
        sift_rs_col_route_ambulkdelete: |a0, a1, a2, a3, a4, a5| unsafe {
            crate::table::col_am::router::sift_rs_col_route_ambulkdelete(a0, a1.cast(), a2, a3, a4, a5)
        },
        #[cfg(feature = "host-pg")]
        sift_rs_col_route_amcanreturn: crate::table::col_am::router::sift_rs_col_route_amcanreturn,
        #[cfg(feature = "host-pg")]
        sift_rs_col_route_aminsert: |index,
                                     values,
                                     isnull,
                                     heap_tid,
                                     heap,
                                     check_unique,
                                     index_unchanged,
                                     index_info,
                                     out_inserted| {
            crate::table::col_am::router::sift_rs_col_route_aminsert(
                crate::table::col_am::router::SiftRsColRouteAminsertArgs {
                    index: index.as_ptr(),
                    values,
                    isnull,
                    heap_tid,
                    heap: heap.as_ptr(),
                    check_unique,
                    index_unchanged,
                    index_info,
                    out_inserted,
                },
            )
        },
        #[cfg(feature = "host-pg")]
        sift_rs_col_route_amvacuumcleanup: |a0, a1, a2, a3| unsafe {
            crate::table::col_am::router::sift_rs_col_route_amvacuumcleanup(a0, a1.cast(), a2, a3)
        },
        #[cfg(feature = "host-pg")]
        sift_r3_raise_err_try: crate::table::common::sift_r3_raise_err_try,
    },
};
