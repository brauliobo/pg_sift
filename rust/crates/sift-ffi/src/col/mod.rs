mod f1;
mod f2;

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
        sift_index_quarantined: sift_pg_agg_plan::plan::maint::entry::sift_index_quarantined,
        #[cfg(feature = "host-pg")]
        sift_quarantine_skips: sift_pg_agg_plan::plan::maint::entry::sift_quarantine_skips,
        #[cfg(feature = "host-pg")]
        sift_member_hash: sift_pg_agg_plan::plan::scope::keymap::sift_member_hash,
    },
    f1: f1::COL_F1,
    f2: f2::COL_F2,
    f2_part: f2::F2_PART,
    f2_store: f2::F2_STORE,
    sys: sift_pg_col::host::sys::SysHost {
        #[cfg(feature = "host-pg")]
        decode_zstd_block: sift_pg_runtime::root::cache::blocks::decode_zstd_block,
        #[cfg(feature = "host-pg")]
        sift_cache_kind_at: sift_pg_runtime::crt::cachebudget_evict::sift_cache_kind_at,
        #[cfg(feature = "host-pg")]
        sift_cache_limit_bytes: sift_pg_runtime::crt::cachebudget_evict::sift_cache_limit_bytes,
        #[cfg(feature = "host-pg")]
        sift_cache_tick: sift_pg_runtime::crt::cachebudget_evict::sift_cache_tick,
        #[cfg(feature = "host-pg")]
        sift_rs_r3_cache_total_bytes:
            sift_pg_runtime::crt::cachebudget_evict::sift_rs_r3_cache_total_bytes,
        #[cfg(feature = "host-pg")]
        sift_extension_unlock: sift_pg_runtime::crt::errctx_extlock::sift_extension_unlock,
        #[cfg(feature = "host-pg")]
        sift_col_marks_paid: sift_pg_runtime::crt::reads::sift_col_marks_paid,
        #[cfg(feature = "host-pg")]
        sift_cwbuf_decoded: sift_pg_runtime::crt::reads::sift_cwbuf_decoded,
        #[cfg(feature = "host-pg")]
        sift_rs_srcfold_any_gated: sift_pg_runtime::crt::src_fold::sift_rs_srcfold_any_gated,
        #[cfg(feature = "host-pg")]
        sift_rs_srcfold_begin_batch: sift_pg_runtime::crt::src_fold::sift_rs_srcfold_begin_batch,
        #[cfg(feature = "host-pg")]
        sift_rs_srcfold_get_raise: sift_pg_runtime::crt::src_fold::sift_rs_srcfold_get_raise,
        #[cfg(feature = "host-pg")]
        sift_rs_srcfold_load_vecs: sift_pg_runtime::crt::src_fold::sift_rs_srcfold_load_vecs,
        #[cfg(feature = "host-pg")]
        sift_rs_srcfold_merge_gran: sift_pg_runtime::crt::src_fold::sift_rs_srcfold_merge_gran,
        #[cfg(feature = "host-pg")]
        sift_rs_srcfold_reset_seen: sift_pg_runtime::crt::src_fold::sift_rs_srcfold_reset_seen,
        #[cfg(feature = "host-pg")]
        sift_rs_srcfold_set_flags: sift_pg_runtime::crt::src_fold::sift_rs_srcfold_set_flags,
        #[cfg(feature = "host-pg")]
        sift_rs_srcfold_state_drop: sift_pg_runtime::crt::src_fold::sift_rs_srcfold_state_drop,
        #[cfg(feature = "host-pg")]
        sift_rs_srcfold_state_new: sift_pg_runtime::crt::src_fold::sift_rs_srcfold_state_new,
        #[cfg(feature = "host-pg")]
        sift_rs_srcfold_take_raises: |st,
                                      bs,
                                      raises,
                                      ncols,
                                      kind,
                                      rows,
                                      tags,
                                      gated_scratch,
                                      ctx,
                                      cb| unsafe {
            sift_pg_runtime::crt::src_fold::sift_rs_srcfold_take_raises(
                sift_pg_runtime::crt::src_fold::SiftRsSrcfoldTakeRaisesArgs {
                    st,
                    bs,
                    raises,
                    ncols,
                    kind,
                    rows,
                    tags,
                    gated_scratch,
                    ctx,
                    cb,
                },
            )
        },
        #[cfg(feature = "host-pg")]
        sift_dsm_list: sift_pg_runtime::csys::dsmreg_entry::sift_dsm_list,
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
        sift_col_shred_strip_image_marks:
            sift_pg_runtime::root::col::jsonb::sift_col_shred_strip_image_marks,
        #[cfg(feature = "host-pg")]
        sift_rs_col_shred_add_present:
            sift_pg_runtime::root::col::jsonb::sift_rs_col_shred_add_present,
        #[cfg(feature = "host-pg")]
        sift_rs_col_shred_create_for:
            sift_pg_runtime::root::col::jsonb::sift_rs_col_shred_create_for,
        #[cfg(feature = "host-pg")]
        sift_rs_col_shred_index_paths:
            sift_pg_runtime::root::col::jsonb::sift_rs_col_shred_index_paths,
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
        sift_rs_names_set_following: sift_pg_runtime::root::col::names::sift_rs_names_set_following,
        #[cfg(feature = "host-pg")]
        sift_rs_names_splice_expr: sift_pg_runtime::root::col::names::sift_rs_names_splice_expr,
        #[cfg(feature = "host-pg")]
        sift_names_list_option: sift_pg_runtime::root::col::names_text::sift_names_list_option,
        #[cfg(feature = "host-pg")]
        sift_names_renamed_option:
            sift_pg_runtime::root::col::names_text::sift_names_renamed_option,
        #[cfg(feature = "host-pg")]
        sift_names_renamed_options:
            sift_pg_runtime::root::col::names_text::sift_names_renamed_options,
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
        sift_rs_col_sql_requires_maintain:
            crate::table::am::col_opts::sift_rs_col_sql_requires_maintain,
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
        sift_rs_conn_route_check_parents:
            crate::table::col_am::conn::sift_rs_conn_route_check_parents,
        #[cfg(feature = "host-pg")]
        sift_rs_conn_route_format1: crate::table::col_am::conn::sift_rs_conn_route_format1,
        #[cfg(feature = "host-pg")]
        sift_rs_conn_route_serving: crate::table::col_am::conn::sift_rs_conn_route_serving,
        #[cfg(feature = "host-pg")]
        sift_rs_conn_serving_index: crate::table::col_am::conn::sift_rs_conn_serving_index,
        #[cfg(feature = "host-pg")]
        sift_rs_jrnl_changed: |heap, index, stamp, snap, cap, heap_rows, out_keys, out_why| unsafe {
            crate::table::col_am::conn::sift_rs_jrnl_changed(
                crate::table::col_am::conn::SiftRsJrnlChangedArgs {
                    heap,
                    index,
                    stamp,
                    snap,
                    cap,
                    heap_rows,
                    out_keys,
                    out_why,
                },
            )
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
        sift_rs_scope_journal_read_stamp:
            crate::table::col_am::conn::sift_rs_scope_journal_read_stamp,
        #[cfg(feature = "host-pg")]
        sift_rs_col_build_lock: crate::table::col_am::lock::sift_rs_col_build_lock,
        #[cfg(feature = "host-pg")]
        sift_rs_col_drain_writers: crate::table::col_am::lock::sift_rs_col_drain_writers,
        #[cfg(feature = "host-pg")]
        sift_rs_col_am_return_walk: crate::table::col_am::options::sift_rs_col_am_return_walk,
        #[cfg(feature = "host-pg")]
        sift_rs_col_amoptions: crate::table::col_am::options::sift_rs_col_amoptions,
        #[cfg(feature = "host-pg")]
        sift_rs_col_option_error: crate::table::col_am::options::sift_rs_col_option_error,
        #[cfg(feature = "host-pg")]
        sift_rs_col_validate_opt: crate::table::col_am::options::sift_rs_col_validate_opt,
        #[cfg(feature = "host-pg")]
        sift_rs_col_warn_f2_build_relopts:
            crate::table::col_am::options::sift_rs_col_warn_f2_build_relopts,
        #[cfg(feature = "host-pg")]
        sift_rs_col_warn_f2_deprecated_relopts:
            crate::table::col_am::options::sift_rs_col_warn_f2_deprecated_relopts,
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
        sift_rs_col_route_ambuildempty:
            crate::table::col_am::router::sift_rs_col_route_ambuildempty,
        #[cfg(feature = "host-pg")]
        sift_rs_col_route_ambuildphasename:
            crate::table::col_am::router::sift_rs_col_route_ambuildphasename,
        #[cfg(feature = "host-pg")]
        sift_rs_col_route_ambulkdelete:
            crate::table::col_am::router::sift_rs_col_route_ambulkdelete,
        #[cfg(feature = "host-pg")]
        sift_rs_col_route_amcanreturn: crate::table::col_am::router::sift_rs_col_route_amcanreturn,
        #[cfg(feature = "host-pg")]
        sift_rs_col_route_amcostestimate: |root,
                                           path,
                                           loop_count,
                                           startup,
                                           total,
                                           selectivity,
                                           correlation,
                                           pages,
                                           err| unsafe {
            crate::table::col_am::router::sift_rs_col_route_amcostestimate(
                crate::table::col_am::router::SiftRsColRouteAmcostestimateArgs {
                    root,
                    path,
                    loop_count,
                    startup,
                    total,
                    selectivity,
                    correlation,
                    pages,
                    err,
                },
            )
        },
        #[cfg(feature = "host-pg")]
        sift_rs_col_route_aminsert: |index,
                                     values,
                                     isnull,
                                     heap_tid,
                                     heap,
                                     check_unique,
                                     index_unchanged,
                                     index_info,
                                     out_inserted| unsafe {
            crate::table::col_am::router::sift_rs_col_route_aminsert(
                crate::table::col_am::router::SiftRsColRouteAminsertArgs {
                    index,
                    values,
                    isnull,
                    heap_tid,
                    heap,
                    check_unique,
                    index_unchanged,
                    index_info,
                    out_inserted,
                },
            )
        },
        #[cfg(feature = "host-pg")]
        sift_rs_col_route_amvacuumcleanup:
            crate::table::col_am::router::sift_rs_col_route_amvacuumcleanup,
        #[cfg(feature = "host-pg")]
        sift_r3_raise_err_try: crate::table::common::sift_r3_raise_err_try,
        #[cfg(feature = "host-pg")]
        sift_rs_row_pack_build: crate::table::row::pack::sift_rs_row_pack_build,
    },
};
