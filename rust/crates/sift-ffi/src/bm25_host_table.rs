use sift_pg_bm25::bm25::{Bm25Host, register_host};
static TABLE: Bm25Host = Bm25Host {
    #[cfg(feature = "host-pg")]
    sift_agg_asof_paths: sift_pg_agg_plan::plan::join::asof_exec::sift_agg_asof_paths,
    #[cfg(feature = "host-pg")]
    sift_agg_path_has_sift_op: sift_pg_agg_plan::plan::join::batch_agg::sift_agg_path_has_sift_op,
    #[cfg(feature = "host-pg")]
    sift_agg_adaptive_branch: sift_pg_agg_plan::plan::cte::exports::sift_agg_adaptive_branch,
    #[cfg(feature = "host-pg")]
    sift_agg_semi_paths: sift_pg_agg_plan::plan::pb::exports::card::sift_agg_semi_paths,
    #[cfg(feature = "host-pg")]
    sift_agg_refuse: sift_pg_agg_plan::plan::pb::exports::sift_agg_refuse,
    #[cfg(feature = "host-pg")]
    sift_agg_rel_paths: sift_pg_agg_plan::plan::pb::exports::sift_agg_rel_paths,
    #[cfg(feature = "host-pg")]
    sift_agg_subquery_ordered: sift_pg_agg_plan::plan::tail::topk_hooks::sift_agg_subquery_ordered,
    #[cfg(feature = "host-pg")]
    sift_agg_upper_paths: |a0, a1, a2, a3, a4| unsafe {
        use sift_pg_base::pg::borrow::PgRef;
        if let (Some(root), Some(input), Some(output)) =
            (PgRef::from_raw(a0.cast()), PgRef::from_raw(a2.cast()), PgRef::from_raw(a3.cast()))
        {
            sift_pg_agg_plan::plan::rewrites::plan::sift_agg_upper_paths(
                root,
                a1,
                input,
                output,
                PgRef::from_raw(a4.cast()),
            )
        }
    },
    #[cfg(feature = "host-pg")]
    sift_strip_relabel: sift_pg_agg_exec::abi::inline::sift_strip_relabel,
    #[cfg(feature = "host-pg")]
    sift_lane_init_page: crate::f1::lane::lane::sift_lane_init_page,
    #[cfg(feature = "host-pg")]
    sift_live2_bounds_header: crate::f1::lane::live2::sift_live2_bounds_header,
    #[cfg(feature = "host-pg")]
    sift_live2_bounds_read: crate::f1::lane::live2::sift_live2_bounds_read,
    #[cfg(feature = "host-pg")]
    sift_live2_clear: crate::f1::lane::live2::sift_live2_clear,
    #[cfg(feature = "host-pg")]
    sift_live2_dead: crate::f1::lane::live2::sift_live2_dead,
    #[cfg(feature = "host-pg")]
    sift_live2_dead_all: crate::f1::lane::live2::sift_live2_dead_all,
    #[cfg(feature = "host-pg")]
    sift_live2_dead_fields: crate::f1::lane::live2::sift_live2_dead_fields,
    #[cfg(feature = "host-pg")]
    sift_live2_dirty: crate::f1::lane::live2::sift_live2_dirty,
    #[cfg(feature = "host-pg")]
    sift_live2_header: crate::f1::lane::live2::sift_live2_header,
    #[cfg(feature = "host-pg")]
    sift_live2_region: crate::f1::lane::live2::sift_live2_region,
    #[cfg(feature = "host-pg")]
    sift_live2_set_bounds: crate::f1::lane::live2::sift_live2_set_bounds,
    #[cfg(feature = "host-pg")]
    sift_live2_set_dead: crate::f1::lane::live2::sift_live2_set_dead,
    #[cfg(feature = "host-pg")]
    sift_live2_write: |wt, generation, nsb, nslots, regions, rows, fields, first, npages| unsafe {
        crate::f1::lane::live2::sift_live2_write(crate::f1::lane::live2::SiftLive2WriteArgs {
            wt,
            generation,
            nsb,
            nslots,
            regions,
            rows,
            fields,
            first,
            npages,
        })
    },
    #[cfg(feature = "host-pg")]
    sift_live_clear: crate::f1::lane::live2::sift_live_clear,
    #[cfg(feature = "host-pg")]
    sift_live_copy: crate::f1::lane::live2::sift_live_copy,
    #[cfg(feature = "host-pg")]
    sift_live_dirty: crate::f1::lane::live2::sift_live_dirty,
    #[cfg(feature = "host-pg")]
    sift_live_ndead: crate::f1::lane::live2::sift_live_ndead,
    #[cfg(feature = "host-pg")]
    sift_live_write: crate::f1::lane::live::sift_live_write,
    #[cfg(feature = "host-pg")]
    sift_seg_mark_dirty: crate::f1::lane::live::sift_seg_mark_dirty,
    #[cfg(feature = "host-pg")]
    sift_seg_read_header: crate::f1::lane::live::sift_seg_read_header,
    #[cfg(feature = "host-pg")]
    sift_lane_link: |index, generation, hdr_blk, lane, cur, hdrsize, limit, fill, arg, crossed| unsafe {
        crate::f1::lane::write::sift_lane_link(crate::f1::lane::write::SiftLaneLinkArgs {
            index,
            generation,
            hdr_blk,
            lane,
            cur,
            hdrsize,
            limit,
            fill,
            arg,
            crossed,
        })
    },
    #[cfg(feature = "host-pg")]
    sift_lane_lock_tail: crate::f1::lane::write::sift_lane_lock_tail,
    #[cfg(feature = "host-pg")]
    raise_ereport: crate::f1::store::host::try_raise_ereport,
    #[cfg(feature = "host-pg")]
    sift_dir_copy: crate::f1::store::store_abi2::sift_dir_copy,
    #[cfg(feature = "host-pg")]
    sift_dir_free: crate::f1::store::store_abi2::sift_dir_free,
    #[cfg(feature = "host-pg")]
    sift_store_free_stats: crate::f1::store::store_abi2::sift_store_free_stats,
    #[cfg(feature = "host-pg")]
    sift_store_meta_has_flag: crate::f1::store::store_abi2::sift_store_meta_has_flag,
    #[cfg(feature = "host-pg")]
    sift_dir_read: crate::f1::store::abi::sift_dir_read,
    #[cfg(feature = "host-pg")]
    sift_dir_version: crate::f1::store::abi::sift_dir_version,
    #[cfg(feature = "host-pg")]
    sift_dir_corpus_stats: crate::f1::store::store::sift_rs_f1_dir_corpus_stats,
    #[cfg(feature = "host-pg")]
    sift_dir_read_memo: crate::f1::store::entry::sift_dir_read_memo,
    #[cfg(feature = "host-pg")]
    sift_recycle: crate::f1::store::entry::sift_recycle,
    #[cfg(feature = "host-pg")]
    sift_store_meta_upgrade_bm25_f21: crate::f1::store::store::sift_rs_f1_store_meta_upgrade_bm25_f21,
    #[cfg(feature = "host-pg")]
    sift_store_new_gen: crate::f1::store::entry::sift_store_new_gen,
    #[cfg(feature = "host-pg")]
    sift_lane_extents: crate::f1::tomb::entry::sift_lane_extents,
    #[cfg(feature = "host-pg")]
    sift_lane_flag_sealed: crate::f1::tomb::entry::sift_lane_flag_sealed,
    #[cfg(feature = "host-pg")]
    sift_lane_refresh: |index,
                        hash,
                        what,
                        hdrsize,
                        format,
                        flags,
                        make_room,
                        gen_out,
                        hdr_blk_out,
                        seg_format_out,
                        tail_out| unsafe {
        crate::f1::tomb::entry::sift_lane_refresh(crate::f1::tomb::entry::SiftLaneRefreshArgs {
            index,
            hash,
            what,
            hdrsize,
            format,
            flags,
            make_room,
            gen_out,
            hdr_blk_out,
            seg_format_out,
            tail_out,
        })
    },
    #[cfg(feature = "host-pg")]
    sift_lane_rotate_ex: crate::f1::tomb::entry::sift_lane_rotate_ex,
    #[cfg(feature = "host-pg")]
    sift_lane_seal_ex: |index, force, hdrsize, format, flags, limit, has_records, sealed_out| unsafe {
        crate::f1::tomb::entry::sift_lane_seal_ex(crate::f1::tomb::entry::SiftLaneSealExArgs {
            index,
            force,
            hdrsize,
            format,
            flags,
            limit,
            has_records,
            sealed_out,
        })
    },
    #[cfg(feature = "host-pg")]
    sift_lane_open: crate::f1::lane::ops::sift_lane_open,
    #[cfg(feature = "host-pg")]
    sift_lane_next: crate::f1::lane::ops::sift_lane_next,
    #[cfg(feature = "host-pg")]
    sift_lane_bulkdelete: crate::f1::lane::ops::sift_lane_bulkdelete,
    #[cfg(feature = "host-pg")]
    sift_lane_verify: crate::f1::lane::lane::sift_lane_verify,
    #[cfg(feature = "host-pg")]
    sift_agg_fetch_cost: sift_pg_agg_plan::plan::pb::read::sift_agg_fetch_cost,
    #[cfg(feature = "host-pg")]
    sift_agg_refuse_enter_level: sift_pg_agg_plan::plan::pb::refuse::sift_agg_refuse_enter_level,
    #[cfg(feature = "host-pg")]
    sift_agg_refuse_leave_level: sift_pg_agg_plan::plan::pb::refuse::sift_agg_refuse_leave_level,
    #[cfg(feature = "host-pg")]
    sift_agg_live_outer_paths: |a0, a1, a2, a3, a4| unsafe {
        use sift_pg_base::pg::borrow::PgRef;
        sift_pg_agg_plan::ile::util::live_paths(
            PgRef::from_raw(a0.cast()),
            a1,
            PgRef::from_raw(a2.cast()),
            PgRef::from_raw(a3.cast()),
            PgRef::from_raw(a4.cast()),
            true,
        )
    },
    #[cfg(feature = "host-pg")]
    sift_agg_live_upper_paths: |a0, a1, a2, a3, a4| unsafe {
        use sift_pg_base::pg::borrow::PgRef;
        sift_pg_agg_plan::ile::util::live_paths(
            PgRef::from_raw(a0.cast()),
            a1,
            PgRef::from_raw(a2.cast()),
            PgRef::from_raw(a3.cast()),
            PgRef::from_raw(a4.cast()),
            false,
        )
    },
    #[cfg(feature = "host-pg")]
    sift_facet_column_of_table: sift_pg_runtime::csys::facet_column::sift_facet_column_of_table,
    #[cfg(feature = "host-pg")]
    sift_facet_column_of_index: sift_pg_runtime::csys::facet_column::sift_facet_column_of_index,
    #[cfg(feature = "host-pg")]
    sift_facet_scan_column: sift_pg_runtime::csys::facet_column::sift_facet_scan_column,
    #[cfg(feature = "host-pg")]
    sift_tbl_read_rules: sift_pg_table::f2::pg::sift_tbl_read_rules,
    #[cfg(feature = "host-pg")]
    sift_index_quarantined: sift_pg_agg_plan_cold::plan::maint::entry::sift_index_quarantined,
    #[cfg(feature = "host-pg")]
    sift_maint_inputs: sift_pg_agg_plan_cold::plan::maint::entry::sift_maint_inputs,
    #[cfg(feature = "host-pg")]
    sift_quarantine_cost: sift_pg_agg_plan_cold::plan::maint::entry::sift_quarantine_cost,
    #[cfg(feature = "host-pg")]
    sift_quarantine_stopped: sift_pg_agg_plan_cold::plan::maint::entry::sift_quarantine_stopped,
    #[cfg(feature = "host-pg")]
    sift_index_known_out: sift_pg_agg_plan_cold::plan::quarantine::orch::sift_index_known_out,
    #[cfg(feature = "host-pg")]
    sift_damage_caught: sift_pg_agg_plan_cold::plan::quarantine::pg::sift_damage_caught,
    #[cfg(feature = "host-pg")]
    sift_quarantine_net: sift_pg_agg_plan_cold::plan::quarantine::pg::sift_quarantine_net,
    #[cfg(feature = "host-pg")]
    sift_quarantine_require: sift_pg_agg_plan_cold::plan::quarantine::pg::sift_quarantine_require,
    #[cfg(feature = "host-pg")]
    sift_agg_window_finish_tlist: sift_pg_agg_plan::plan::node::misc::sift_agg_window_finish_tlist,
    #[cfg(feature = "host-pg")]
    sift_uniq_persist_stats: sift_pg_f2_storage::storage::l0::uniq::persist::sift_uniq_persist_stats,
    #[cfg(feature = "host-pg")]
    sift_cache_tick: sift_pg_runtime::crt::cachebudget_evict::sift_cache_tick,
    #[cfg(feature = "host-pg")]
    sift_cache_delete_context: sift_pg_runtime::crt::cachebudget_ops::sift_cache_delete_context,
    #[cfg(feature = "host-pg")]
    sift_xact_touch: sift_pg_runtime::crt::dispatch::sift_xact_touch,
    #[cfg(feature = "host-pg")]
    sift_errctx_pop: sift_pg_runtime::crt::errctx_extlock::sift_errctx_pop,
    #[cfg(feature = "host-pg")]
    sift_errctx_push: sift_pg_runtime::crt::errctx_extlock::sift_errctx_push,
    #[cfg(feature = "host-pg")]
    #[cfg(feature = "host-pg")]
    #[cfg(feature = "host-pg")]
    #[cfg(feature = "host-pg")]
    sift_cache_adopt: sift_pg_runtime::crt::host::cache_prog::sift_cache_adopt,
    #[cfg(feature = "host-pg")]
    sift_cache_commit: sift_pg_runtime::crt::host::cache_prog::sift_cache_commit,
    #[cfg(feature = "host-pg")]
    sift_cache_create_context: sift_pg_runtime::crt::host::cache_prog::sift_cache_create_context,
    #[cfg(feature = "host-pg")]
    sift_cache_create_context_in: sift_pg_runtime::crt::host::cache_prog::sift_cache_create_context_in,
    #[cfg(feature = "host-pg")]
    sift_cache_free: sift_pg_runtime::crt::host::cache_prog::sift_cache_free,
    #[cfg(feature = "host-pg")]
    sift_cache_room: sift_pg_runtime::crt::host::cache_prog::sift_cache_room,
    #[cfg(feature = "host-pg")]
    sift_cache_total_bytes: sift_pg_runtime::crt::host::cache_prog::sift_cache_total_bytes,
    #[cfg(feature = "host-pg")]
    sift_meta_peek_format: sift_pg_runtime::crt::host::io_meta::sift_meta_peek_format,
    #[cfg(feature = "host-pg")]
    sift_store_verify: sift_pg_runtime::crt::host::io_meta::sift_store_verify,
    #[cfg(feature = "host-pg")]
    sift_sr_get: sift_pg_runtime::crt::host::io_reader::sift_sr_get,
    #[cfg(feature = "host-pg")]
    sift_sr_init: sift_pg_runtime::crt::host::io_reader::sift_sr_init,
    #[cfg(feature = "host-pg")]
    sift_sr_prefetch_multi: sift_pg_runtime::crt::host::io_reader::sift_sr_prefetch_multi,
    #[cfg(feature = "host-pg")]
    sift_store_init_meta: sift_pg_runtime::crt::host::io_stream::sift_store_init_meta,
    #[cfg(feature = "host-pg")]
    sift_sw_begin: sift_pg_runtime::crt::host::io_stream::sift_sw_begin,
    #[cfg(feature = "host-pg")]
    sift_sw_begin_emit: sift_pg_runtime::crt::host::io_stream::sift_sw_begin_emit,
    #[cfg(feature = "host-pg")]
    sift_sw_begin_spool: |a0| unsafe { sift_pg_runtime::crt::host::io_stream::sift_sw_begin_spool(a0.cast()) },
    #[cfg(feature = "host-pg")]
    sift_sw_finish: sift_pg_runtime::crt::host::io_stream::sift_sw_finish,
    #[cfg(feature = "host-pg")]
    sift_sw_write: sift_pg_runtime::crt::host::io_stream::sift_sw_write,
    #[cfg(feature = "host-pg")]
    sift_wt_abort: sift_pg_runtime::crt::host::io_stream::sift_wt_abort,
    #[cfg(feature = "host-pg")]
    sift_wt_begin: sift_pg_runtime::crt::host::io_stream::sift_wt_begin,
    #[cfg(feature = "host-pg")]
    sift_wt_bm25_f21: sift_pg_runtime::crt::host::io_stream::sift_wt_bm25_f21,
    #[cfg(feature = "host-pg")]
    sift_wt_bulk_pages: sift_pg_runtime::crt::host::io_stream::sift_wt_bulk_pages,
    #[cfg(feature = "host-pg")]
    sift_wt_charge: sift_pg_runtime::crt::host::io_stream::sift_wt_charge,
    #[cfg(feature = "host-pg")]
    sift_wt_expect: sift_pg_runtime::crt::host::io_stream::sift_wt_expect,
    #[cfg(feature = "host-pg")]
    sift_wt_finish: sift_pg_runtime::crt::host::io_stream::sift_wt_finish,
    #[cfg(feature = "host-pg")]
    sift_wt_index: sift_pg_runtime::crt::host::io_stream::sift_wt_index,
    #[cfg(feature = "host-pg")]
    sift_index_pages: crate::f1::store::pages::sift_index_pages,
    #[cfg(feature = "host-pg")]
    sift_target_expects: sift_pg_runtime::crt::host::target::sift_target_expects,
    #[cfg(feature = "host-pg")]
    sift_target_give_back: sift_pg_runtime::crt::host::target::sift_target_give_back,
    #[cfg(feature = "host-pg")]
    sift_target_is_bulk: sift_pg_runtime::crt::host::target::sift_target_is_bulk,
    #[cfg(feature = "host-pg")]
    sift_target_take: sift_pg_runtime::crt::host::target::sift_target_take,
    #[cfg(feature = "host-pg")]
    sift_target_write: sift_pg_runtime::crt::host::target::sift_target_write,
    #[cfg(feature = "host-pg")]
    sift_wt_pace_worker: sift_pg_runtime::crt::host::io_stream::sift_wt_pace_worker,
    #[cfg(feature = "host-pg")]
    sift_explain_index: sift_pg_runtime::crt::host::misc::sift_explain_index,
    #[cfg(feature = "host-pg")]
    sift_col_is_index: sift_pg_runtime::crt::host::pg_syms::sift_col_is_index,
    #[cfg(feature = "host-pg")]
    sift_db_has_extension: sift_pg_runtime::crt::host::pg_syms::sift_db_has_extension,
    #[cfg(feature = "host-pg")]
    sift_mem_allocset_create: sift_pg_runtime::crt::host::memory_transactions::sift_mem_allocset_create,
    #[cfg(feature = "host-pg")]
    sift_subxact_must_rethrow: sift_pg_runtime::crt::host::memory_transactions::sift_subxact_must_rethrow,
    #[cfg(feature = "host-pg")]
    sift_subxact_rethrow: sift_pg_runtime::crt::host::memory_transactions::sift_subxact_rethrow,
    #[cfg(feature = "host-pg")]
    index_analyzer_options: sift_pg_runtime::crt::host::sql_inspect::index_analyzer_options,
    #[cfg(feature = "host-pg")]
    sift_inspect_expect: sift_pg_runtime::crt::host::sql_inspect::sift_inspect_expect,
    #[cfg(feature = "host-pg")]
    require_inspect_access: sift_pg_runtime::crt::host::sql_inspect::require_inspect_access,
    #[cfg(feature = "host-pg")]
    sift_check_inspect: sift_pg_runtime::crt::host::sql_inspect::sift_check_inspect,
    #[cfg(feature = "host-pg")]
    sift_inspect_require_ready: sift_pg_runtime::crt::host::sql_inspect::sift_inspect_require_ready,
    #[cfg(feature = "host-pg")]
    sift_check_maintain: sift_pg_runtime::crt::host::worker_par::sift_check_maintain,
    #[cfg(feature = "host-pg")]
    sift_par_end: sift_pg_runtime::crt::host::worker_par::sift_par_end,
    #[cfg(feature = "host-pg")]
    sift_par_enter: sift_pg_runtime::crt::host::worker_par::sift_par_enter,
    #[cfg(feature = "host-pg")]
    sift_par_launch: sift_pg_runtime::crt::host::worker_par::sift_par_launch,
    #[cfg(feature = "host-pg")]
    sift_par_setup: sift_pg_runtime::crt::host::worker_par::sift_par_setup,
    #[cfg(feature = "host-pg")]
    sift_par_stop: sift_pg_runtime::crt::host::worker_par::sift_par_stop,
    #[cfg(feature = "host-pg")]
    sift_par_wait: sift_pg_runtime::crt::host::worker_par::sift_par_wait,
    #[cfg(feature = "host-pg")]
    sift_par_worker_end: sift_pg_runtime::crt::host::worker_par::sift_par_worker_end,
    #[cfg(feature = "host-pg")]
    sift_worker_ok: sift_pg_runtime::crt::host::worker_par::sift_worker_ok,
    #[cfg(feature = "host-pg")]
    sift_mem_budget_bytes: sift_pg_runtime::crt::memtrack::sift_mem_budget_bytes,
    #[cfg(feature = "host-pg")]
    sift_mem_init_sub: sift_pg_runtime::crt::memtrack::sift_mem_init_sub,
    #[cfg(feature = "host-pg")]
    sift_mem_maint_kb: sift_pg_runtime::crt::memtrack::sift_mem_maint_kb,
    #[cfg(feature = "host-pg")]
    sift_mem_par_budget: sift_pg_runtime::crt::memtrack::sift_mem_par_budget,
    #[cfg(feature = "host-pg")]
    sift_mem_sort_kb: sift_pg_runtime::crt::memtrack::sift_mem_sort_kb,
    #[cfg(feature = "host-pg")]
    sift_mem_trim_if_free: sift_pg_runtime::crt::memtrack::sift_mem_trim_if_free,
    #[cfg(feature = "host-pg")]
    sift_log_maint: sift_pg_runtime::crt::ops_inspect::sift_log_maint,
    #[cfg(feature = "host-pg")]
    sift_par_divisor: sift_pg_runtime::crt::parbuild::sift_par_divisor,
    #[cfg(feature = "host-pg")]
    sift_progress_build: sift_pg_runtime::crt::progress_ops::sift_progress_build,
    #[cfg(feature = "host-pg")]
    sift_progress_build_count: sift_pg_runtime::crt::progress_ops::sift_progress_build_count,
    #[cfg(feature = "host-pg")]
    sift_progress_build_end: sift_pg_runtime::crt::progress_ops::sift_progress_build_end,
    #[cfg(feature = "host-pg")]
    sift_progress_build_mem: sift_pg_runtime::crt::progress_ops::sift_progress_build_mem,
    #[cfg(feature = "host-pg")]
    sift_progress_build_phase: sift_pg_runtime::crt::progress_ops::sift_progress_build_phase,
    #[cfg(feature = "host-pg")]
    sift_progress_build_rows: sift_pg_runtime::crt::progress_ops::sift_progress_build_rows,
    #[cfg(feature = "host-pg")]
    sift_progress_checkpoint: sift_pg_runtime::crt::progress_ops::sift_progress_checkpoint,
    #[cfg(feature = "host-pg")]
    sift_sr_release: sift_pg_runtime::crt::reader::sift_sr_release,
    #[cfg(feature = "host-pg")]
    sift_sr_unlock: sift_pg_runtime::crt::reader::sift_sr_unlock,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_mem_assert_within: sift_pg_runtime::crt::test::mem_leak::sift_mem_assert_within,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_mem_end: sift_pg_runtime::crt::memtrack::sift_mem_end,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_memtrack_note: sift_pg_runtime::crt::test::mem_leak::sift_memtrack_note,
    #[cfg(feature = "host-pg")]
    sift_job_name: sift_pg_runtime::crt::worker::sift_job_name,
    #[cfg(feature = "host-pg")]
    sift_store_ops_any: sift_pg_runtime::csys::store::sift_store_ops_any,
    #[cfg(feature = "host-pg")]
    sift_vis_end: sift_pg_runtime::csys::vis_entry::sift_vis_end,
    #[cfg(feature = "host-pg")]
    sift_vis_begin: sift_pg_runtime::csys::vis_entry::sift_vis_begin,
    #[cfg(feature = "host-pg")]
    sift_vis_fetch: sift_pg_runtime::csys::vis_entry::sift_vis_fetch,
    #[cfg(feature = "host-pg")]
    sift_vis_filter_page: sift_pg_runtime::csys::vis_entry::sift_vis_filter_page,
    #[cfg(feature = "host-pg")]
    sift_vis_sb_mask: sift_pg_runtime::csys::vis_entry::sift_vis_sb_mask,
    #[cfg(feature = "host-pg")]
    maint_lock_mode: sift_pg_runtime::maint::core::maint_lock_mode,
    #[cfg(feature = "host-pg")]
    maint_unlock_mode: sift_pg_runtime::maint::core::maint_unlock_mode,
    #[cfg(feature = "host-pg")]
    sift_cwbuf_decoded: sift_pg_runtime::crt::reads::sift_cwbuf_decoded,
    #[cfg(feature = "host-pg")]
    sift_maint_kind_backoff_ms: |meta, p0| unsafe {
        sift_pg_runtime::maint::core_ops_req::sift_maint_kind_backoff_ms(meta.cast(), p0)
    },
    #[cfg(feature = "host-pg")]
    sift_maint_register_worker: sift_pg_runtime::maint::core_ops_req::sift_maint_register_worker,
    #[cfg(feature = "host-pg")]
    sift_maint_replace: sift_pg_runtime::maint::core_ops_req::sift_maint_replace,
    #[cfg(feature = "host-pg")]
    sift_maint_request_worker: sift_pg_runtime::maint::core_ops_req::sift_maint_request_worker,
    #[cfg(feature = "host-pg")]
    sift_maint_worker_stay: sift_pg_runtime::maint::core_ops_req::sift_maint_worker_stay,
    #[cfg(feature = "host-pg")]
    sift_try_open_index: sift_pg_runtime::maint::core_ops_req::sift_try_open_index,
    #[cfg(feature = "host-pg")]
    sift_maint_worker_options: sift_pg_runtime::maint::pacer::sift_maint_worker_options,
    #[cfg(feature = "host-pg")]
    sift_pacer_note_foreground: sift_pg_runtime::maint::pacer::sift_pacer_note_foreground,
    #[cfg(feature = "host-pg")]
    sift_snap_vis_bytes: sift_pg_runtime::root::vis_snapkey::sift_snap_vis_bytes,
    #[cfg(feature = "host-pg")]
    sift_snap_vis_copy: sift_pg_runtime::root::vis_snapkey::sift_snap_vis_copy,
    #[cfg(feature = "host-pg")]
    sift_snap_vis_equal: sift_pg_runtime::root::vis_snapkey::sift_snap_vis_equal,
    sift_sw_write_spool: sift_pg_runtime::runtime::stream::sift_sw_write_spool,
    sift_wt_write_seghdr: sift_pg_runtime::runtime::stream::sift_wt_write_seghdr,
    #[cfg(feature = "host-pg")]
    sift_agg_join_paths: sift_pg_agg_plan::plan::join::search::exports::sift_agg_join_paths,
    #[cfg(feature = "host-pg")]
    sift_agg_materialize_inner: sift_pg_agg_plan::plan::join::search::exports::sift_agg_materialize_inner,
    #[cfg(feature = "host-pg")]
    sift_agg_rels_have_index: sift_pg_agg_plan::plan::join::search::exports::sift_agg_rels_have_index,
    #[cfg(feature = "host-pg")]
    sift_query_touches_sift: sift_pg_agg_plan::plan::join::search::exports::sift_query_touches_sift,
    #[cfg(feature = "host-pg")]
    sift_agg_unnest_apply_rel: sift_pg_agg_plan::plan::unnest::plan_cost::sift_agg_unnest_apply_rel,
};
pub(super) fn register() {
    register_host(&TABLE);
}
