use sift_pg_f2_scope::host::{F2ScopeHost, register_host};
static TABLE: F2ScopeHost = F2ScopeHost {
    sift_agg_pgexpr_item: crate::f2::agg::map::kmap::sift_agg_pgexpr_item,
    sift_agg_preagg_fn_map: crate::f2::agg::preagg::elem::dicts::sift_agg_preagg_fn_map,
    sift_agg_preagg_fn_ok: crate::f2::agg::preagg::elem::dicts::sift_agg_preagg_fn_ok,
    sift_agg_preagg_month_start_date: crate::f2::agg::preagg::elem_month::plan::sift_agg_preagg_month_start_date,
    sift_agg_preagg_visible_parts: |heap, base, snap, plan_p, att_bloom| unsafe {
        crate::f2::agg::preagg::core::source::sift_agg_preagg_visible_parts(
            &*heap,
            &*base,
            snap,
            plan_p.cast(),
            att_bloom,
        )
    },
    sift_agg_vis_free: crate::f2::agg::stats::vis::sift_agg_vis_free,
    sift_agg_vis_open: |m, v, index| unsafe { crate::f2::agg::stats::vis::sift_agg_vis_open(m, v, index.as_ref()) },
    sift_agg_vis_part: crate::f2::agg::stats::vis::sift_agg_vis_part,
    sift_agg_vis_part_visible: crate::f2::agg::stats::vis::sift_agg_vis_part_visible,
    sift_cache_cx_bytes: sift_pg_runtime::crt::cachebudget_evict::sift_cache_cx_bytes,
    sift_cache_register: sift_pg_runtime::crt::cachebudget_evict::sift_cache_register,
    sift_cache_room: sift_pg_runtime::crt::host::cache_prog::sift_cache_room,
    sift_cache_tick: sift_pg_runtime::crt::cachebudget_evict::sift_cache_tick,
    sift_col_int_datum: sift_pg_runtime::root::col::types::sift_col_int_datum,
    sift_conn_has: |k, v| unsafe { crate::f1::conn::sift_conn_has(&*k, v) },
    sift_conn_keys_free: |k| unsafe { crate::f1::conn::sift_conn_keys_free(&mut *k) },
    sift_conn_why_name: |why| crate::f1::conn::sift_conn_why_name(why).as_ptr(),
    sift_damage_caught: sift_pg_runtime::maint::sift_damage_caught,
    sift_errctx_pop: sift_pg_runtime::crt::errctx_extlock::sift_errctx_pop,
    sift_errctx_push: sift_pg_runtime::crt::errctx_extlock::sift_errctx_push,
    sift_f2_agg_dict_resolve_cached: crate::f2::agg::scan::fill::member::sift_f2_agg_dict_resolve_cached,
    sift_f2_pace_pay: sift_pg_runtime::maint::pace_crash::sift_f2_pace_pay,
    sift_f2_pull_stats: crate::f2::agg::sink::core::sift_f2_pull_stats,
    sift_f2_step_budget: sift_pg_runtime::maint::pace_crash::sift_f2_step_budget,
    sift_f2_store_attr_leaves: crate::f2::agg::source::store_schema::sift_f2_store_attr_leaves,
    sift_f2rs_unnest_dict_map_needs: |ncols,
                                      eused0,
                                      force_all_fact,
                                      has_rslot_elem_use,
                                      nan_refused,
                                      direct_slots,
                                      ndirect,
                                      non_dict_dim_fslots,
                                      nfslots,
                                      on_dim_rslots,
                                      non_rslots,
                                      all_rslots,
                                      nall_rslots,
                                      fact_need_out| unsafe {
        crate::f2::agg::scan::topn_unnest::sift_f2rs_unnest_dict_map_needs(
            crate::f2::agg::scan::topn_unnest::SiftF2rsUnnestDictMapNeedsArgs {
                ncols,
                eused0,
                force_all_fact,
                has_rslot_elem_use,
                nan_refused,
                direct_slots,
                ndirect,
                non_dict_dim_fslots,
                nfslots,
                on_dim_rslots,
                non_rslots,
                all_rslots,
                nall_rslots,
                fact_need_out,
            },
        )
    },
    sift_f2rs_unnest_dict_pair_finish: |mmatch,
                                        nuniq,
                                        unique_keys,
                                        dim_next,
                                        dim_nrows,
                                        uniq_slot,
                                        miss_row,
                                        miss_uid,
                                        nmiss,
                                        pair_ht,
                                        match_out,
                                        m| unsafe {
        crate::f2::agg::scan::topn_unnest::sift_f2rs_unnest_dict_pair_finish(
            crate::f2::agg::scan::topn_unnest::SiftF2rsUnnestDictPairFinishArgs {
                mmatch,
                nuniq,
                unique_keys,
                dim_next,
                dim_nrows,
                uniq_slot,
                miss_row,
                miss_uid,
                nmiss,
                pair_ht,
                match_out,
                m,
            },
        )
    },
    sift_f2rs_unnest_dict_pair_lookup: |pidx,
                                        codes_out,
                                        m,
                                        dict_n,
                                        has_kexpr,
                                        kexpr_valid,
                                        attr_type,
                                        attr_all_valid,
                                        attr_valid,
                                        attr_data,
                                        attr_len,
                                        pair_ht,
                                        pair_used,
                                        match_out,
                                        uniq_attr,
                                        uniq_code,
                                        uniq_slot,
                                        miss_row,
                                        miss_uid,
                                        nuniq_out,
                                        nmiss_out| unsafe {
        crate::f2::agg::scan::topn_unnest::sift_f2rs_unnest_dict_pair_lookup(
            crate::f2::agg::scan::topn_unnest::SiftF2rsUnnestDictPairLookupArgs {
                pidx,
                codes_out,
                m,
                dict_n,
                has_kexpr,
                kexpr_valid,
                attr_type,
                attr_all_valid,
                attr_valid,
                attr_data,
                attr_len,
                pair_ht,
                pair_used,
                match_out,
                uniq_attr,
                uniq_code,
                uniq_slot,
                miss_row,
                miss_uid,
                nuniq_out,
                nmiss_out,
            },
        )
    },
    sift_f2rs_unnest_dict_use_budget: |dict_n,
                                       strview_sz,
                                       vec_pad,
                                       pair_slot_sz,
                                       drv_widths,
                                       ndrv,
                                       dim_kexpr_widths,
                                       dim_1key_flags,
                                       ndims| unsafe {
        crate::f2::agg::scan::topn_unnest::sift_f2rs_unnest_dict_use_budget(
            crate::f2::agg::scan::topn_unnest::SiftF2rsUnnestDictUseBudgetArgs {
                dict_n,
                strview_sz,
                vec_pad,
                pair_slot_sz,
                drv_widths,
                ndrv,
                dim_kexpr_widths,
                dim_1key_flags,
                ndims,
            },
        )
    },
    sift_f2rs_unnest_gather_1key: crate::f2::agg::scan::topn_unnest::sift_f2rs_unnest_gather_1key,
    sift_f2rs_unnest_gather_u32: crate::f2::agg::scan::topn_unnest::sift_f2rs_unnest_gather_u32,
    sift_horizon_read_guard: sift_pg_runtime::crt::horizon::sift_horizon_read_guard,
    sift_horizon_read_unguard: sift_pg_runtime::crt::horizon::sift_horizon_read_unguard,
    sift_horizon_vacuum_read_end: sift_pg_runtime::crt::horizon::sift_horizon_vacuum_read_end,
    sift_horizon_vacuum_reading: sift_pg_runtime::crt::horizon::sift_horizon_vacuum_reading,
    sift_maint_aux_workers: sift_pg_runtime::maint::runtime_loops::sift_maint_aux_workers,
    sift_maint_clear_job_err: sift_pg_runtime::maint::table::sift_maint_clear_job_err,
    sift_maint_here_available: sift_pg_runtime::maint::runtime::sift_maint_here_available,
    sift_maint_note_derived_building: sift_pg_runtime::maint::table::sift_maint_note_derived_building,
    sift_maint_objects: sift_pg_runtime::maint::runtime_loops::sift_maint_objects,
    sift_maint_page_write_cost: sift_pg_runtime::maint::runtime_loops::sift_maint_page_write_cost,
    sift_maint_set_phase: sift_pg_runtime::maint::runtime_loops::sift_maint_set_phase,
    sift_maint_skip: sift_pg_runtime::maint::runtime_loops::sift_maint_skip,
    sift_maint_stage: sift_pg_runtime::maint::runtime_loops::sift_maint_stage,
    sift_maint_standby_blocks_tail: sift_pg_runtime::maint::pace_crash::sift_maint_standby_blocks_tail,
    sift_maint_standby_streams: crate::f1::store::space_ops::sift_maint_standby_streams,
    sift_maint_step_active: sift_pg_runtime::maint::runtime::sift_maint_step_active,
    sift_maint_step_bytes: sift_pg_runtime::maint::runtime::sift_maint_step_bytes,
    sift_maint_step_can_reserve_since: sift_pg_runtime::maint::runtime_loops::sift_maint_step_can_reserve_since,
    sift_maint_step_can_write_est: sift_pg_runtime::maint::runtime_loops::sift_maint_step_can_write_est,
    sift_maint_step_can_write_since: sift_pg_runtime::maint::runtime_loops::sift_maint_step_can_write_since,
    sift_maint_step_cap_yield: sift_pg_runtime::maint::step_drain::sift_maint_step_cap_yield,
    sift_maint_step_lock_waiter: sift_pg_runtime::maint::step_drain::sift_maint_step_lock_waiter,
    sift_maint_step_spent: sift_pg_runtime::maint::runtime::sift_maint_step_spent,
    sift_maint_step_watch_rel: sift_pg_runtime::maint::step_drain::sift_maint_step_watch_rel,
    sift_maint_worker_options: sift_pg_runtime::maint::pacer::sift_maint_worker_options,
    sift_mem_allocset_create: sift_pg_runtime::crt::host::memory_transactions::sift_mem_allocset_create,
    sift_mem_allocset_exact_create: sift_pg_runtime::crt::host::memory_transactions::sift_mem_allocset_exact_create,
    sift_mem_budget_bytes: sift_pg_runtime::crt::memtrack::sift_mem_budget_bytes,
    sift_mem_delete_release: sift_pg_runtime::crt::memtrack::sift_mem_delete_release,
    sift_mem_end: sift_pg_runtime::crt::memtrack::sift_mem_end,
    sift_mem_init: sift_pg_runtime::crt::host::memory_transactions::sift_mem_init,
    sift_mem_init_sub: sift_pg_runtime::crt::memtrack::sift_mem_init_sub,
    sift_mem_par_budget: sift_pg_runtime::crt::memtrack::sift_mem_par_budget,
    sift_mem_pressure: sift_pg_runtime::crt::memtrack::sift_mem_pressure,
    #[cfg(feature = "testing")]
    sift_memtrack_note: sift_pg_runtime::crt::test::mem_leak::sift_memtrack_note,
    sift_mem_raw_bytes: sift_pg_runtime::crt::memtrack::sift_mem_raw_bytes,
    sift_mem_rebase: sift_pg_runtime::crt::memtrack::sift_mem_rebase,
    sift_mem_reset_release: sift_pg_runtime::crt::memtrack::sift_mem_reset_release,
    sift_mem_shared_pressure: sift_pg_runtime::crt::memtrack::sift_mem_shared_pressure,
    sift_mem_sort_kb: sift_pg_runtime::crt::memtrack::sift_mem_sort_kb,
    sift_mem_trim_os: sift_pg_runtime::crt::memtrack::sift_mem_trim_os,
    sift_mem_used: sift_pg_runtime::crt::memtrack::sift_mem_used,
    sift_mem_would_exceed: sift_pg_runtime::crt::memtrack::sift_mem_would_exceed,
    sift_meta_is_f2: sift_pg_runtime::crt::host::io_meta::sift_meta_is_f2,
    sift_meta_memo_inval: sift_pg_runtime::crt::meta_peek::sift_meta_memo_inval,
    sift_meta_resolve_minor: sift_pg_runtime::crt::host::io_meta::sift_meta_resolve_minor,
    sift_pacer_defer: sift_pg_runtime::maint::pacer::sift_pacer_defer,
    sift_par_barrier_arrive: sift_pg_runtime::crt::host::worker_par::sift_par_barrier_arrive,
    sift_par_barrier_await: sift_pg_runtime::crt::host::worker_par::sift_par_barrier_await,
    sift_par_barrier_finish: sift_pg_runtime::crt::parbuild::sift_par_barrier_finish,
    sift_par_barrier_init: sift_pg_runtime::crt::host::worker_par::sift_par_barrier_init,
    sift_par_barrier_join: sift_pg_runtime::crt::parbuild::sift_par_barrier_join,
    sift_par_barrier_lead: sift_pg_runtime::crt::host::worker_par::sift_par_barrier_lead,
    sift_par_barrier_leave: sift_pg_runtime::crt::parbuild::sift_par_barrier_leave,
    sift_par_end: sift_pg_runtime::crt::host::worker_par::sift_par_end,
    sift_par_pool_drain: sift_pg_runtime::csys::par_pool::sift_par_pool_drain,
    sift_par_pool_start: sift_pg_runtime::csys::par_pool::sift_par_pool_start,
    sift_par_pool_threads: sift_pg_runtime::csys::par_pool::sift_par_pool_threads,
    sift_par_wait: sift_pg_runtime::crt::host::worker_par::sift_par_wait,
    sift_par_worker_begin: sift_pg_runtime::crt::host::worker_par::sift_par_worker_begin,
    sift_par_worker_end: sift_pg_runtime::crt::host::worker_par::sift_par_worker_end,
    sift_pin_cache_bytes: sift_pg_runtime::root::cache::slot::sift_pin_cache_bytes,
    sift_pin_cache_claim: sift_pg_runtime::root::cache::slot::sift_pin_cache_claim,
    sift_pin_cache_drop: sift_pg_runtime::root::cache::slot::sift_pin_cache_drop,
    sift_pin_cache_drop_all: sift_pg_runtime::root::cache::slot::sift_pin_cache_drop_all,
    sift_pin_cache_drop_if: sift_pg_runtime::root::cache::slot::sift_pin_cache_drop_if,
    sift_pin_cache_evict_one: sift_pg_runtime::root::cache::slot::sift_pin_cache_evict_one,
    sift_pin_cache_fill: sift_pg_runtime::root::cache::slot::sift_pin_cache_fill,
    sift_pin_cache_oldest: sift_pg_runtime::root::cache::slot::sift_pin_cache_oldest,
    sift_pin_cache_pin: sift_pg_runtime::root::cache::slot::sift_pin_cache_pin,
    sift_pin_cache_replace: sift_pg_runtime::root::cache::slot::sift_pin_cache_replace,
    sift_pin_cache_touch: sift_pg_runtime::root::cache::slot::sift_pin_cache_touch,
    sift_pin_cache_unpin: sift_pg_runtime::root::cache::slot::sift_pin_cache_unpin,
    sift_pin_cache_victim: sift_pg_runtime::root::cache::slot::sift_pin_cache_victim,
    sift_preagg_stored_candidates: crate::f2::agg::preagg::core::source::sift_preagg_stored_candidates,
    sift_preagg_stored_close: crate::f2::agg::preagg::core::source_ledger::sift_preagg_stored_close,
    sift_preagg_stored_ensure_ledger: |stored| unsafe {
        sift_pg_base::pg::error::callback_result(
            crate::f2::agg::preagg::core::source_ledger::sift_preagg_stored_ensure_ledger(stored.as_mut()),
        )
    },
    sift_preagg_stored_open: crate::f2::agg::preagg::core::source::sift_preagg_stored_open,
    sift_preagg_stored_part: crate::f2::agg::preagg::core::source_ledger::sift_preagg_stored_part,
    sift_progress_begin: sift_pg_runtime::crt::progress_ops::sift_progress_begin,
    sift_progress_build: sift_pg_runtime::crt::progress_ops::sift_progress_build,
    sift_progress_build_count: sift_pg_runtime::crt::progress_ops::sift_progress_build_count,
    sift_progress_build_end: sift_pg_runtime::crt::progress_ops::sift_progress_build_end,
    sift_progress_build_inputs: sift_pg_runtime::crt::progress_ops::sift_progress_build_inputs,
    sift_progress_build_mem: sift_pg_runtime::crt::progress_ops::sift_progress_build_mem,
    sift_progress_build_phase: sift_pg_runtime::crt::progress_ops::sift_progress_build_phase,
    sift_progress_build_refresh: sift_pg_runtime::crt::progress_ops::sift_progress_build_refresh,
    sift_progress_build_rows: sift_pg_runtime::crt::progress_ops::sift_progress_build_rows,
    sift_progress_build_unit: sift_pg_runtime::crt::progress_ops::sift_progress_build_unit,
    sift_progress_checkpoint: sift_pg_runtime::crt::progress_ops::sift_progress_checkpoint,
    sift_progress_end_more: sift_pg_runtime::crt::progress_ops::sift_progress_end_more,
    sift_progress_in_build: sift_pg_runtime::crt::progress_ops::sift_progress_in_build,
    sift_progress_subphase: sift_pg_runtime::crt::progress_ops::sift_progress_subphase,
    sift_r3_pg_list_append_in: crate::f2::agg::leaf::pg_bridge_a::sift_r3_pg_list_append_in,
    sift_r3_rs_f2_store_bind_quals: |rel, store, q, econtext, err| unsafe {
        sift_pg_base::guard::result_to_status(
            err,
            crate::f2::agg::source::store_plan::sift_r3_pg_store_bind_quals(rel, store, q.cast(), econtext),
        )
    },
    sift_r3_rs_f2_store_compile_quals: |rel, store, quals, jsonqual, cx, out, err| unsafe {
        sift_pg_base::guard::result_to_status(
            err,
            crate::f2::agg::source::store_plan::sift_r3_pg_store_compile_quals(
                rel,
                store,
                quals,
                jsonqual,
                cx,
                out.cast(),
            ),
        )
    },
    sift_r3_rs_pull_begin: |rel, snap, spec, out, err| unsafe {
        sift_pg_base::guard::result_to_status(
            err,
            crate::f2::agg::sink::core::sift_r3_rs_pull_begin(&*rel, snap, &*spec.cast()).map(|v| {
                sift_pg_base::guard::write_opt(out, v);
            }),
        )
    },
    sift_r3_rs_pull_begin_units: |index, snap, spec, staged, out, err| unsafe {
        sift_pg_base::guard::result_to_status(
            err,
            crate::f2::agg::sink::core::sift_r3_rs_pull_begin_units(
                &*index,
                snap,
                &*spec.cast(),
                staged.cast::<sift_abi::HostPendingIndex>().as_ref(),
            )
            .map(|v| sift_pg_base::guard::write_opt(out, v)),
        )
    },
    sift_r3_rs_pull_end: |ptr, err| unsafe {
        sift_pg_base::guard::result_to_status(err, crate::f2::agg::sink::core::sift_r3_rs_pull_end(ptr))
    },
    sift_r3_rs_pull_next: |ptr, out, err| unsafe {
        sift_pg_base::guard::result_to_status(
            err,
            crate::f2::agg::sink::granule::sift_r3_rs_pull_next(ptr).map(|v| {
                sift_pg_base::guard::write_opt(out, v.cast());
            }),
        )
    },
    sift_r3_rs_pull_payload: |ptr, i, row, len_out, out, err| unsafe {
        sift_pg_base::guard::result_to_status(
            err,
            crate::f2::agg::sink::granule::sift_r3_rs_pull_payload(ptr, i, row).map(|(bytes, len)| {
                sift_pg_base::guard::write_opt(len_out, len);
                sift_pg_base::guard::write_opt(out, bytes);
            }),
        )
    },
    sift_r3_rs_pull_tag: |ptr, i, row, out, err| unsafe {
        sift_pg_base::guard::result_to_status(
            err,
            crate::f2::agg::sink::granule::sift_r3_rs_pull_tag(ptr.cast(), i, row).map(|v| {
                sift_pg_base::guard::write_opt(out, v);
            }),
        )
    },
    sift_r3_rs_pull_unit: |ptr, part, first, n, err| unsafe {
        sift_pg_base::guard::result_to_status(
            err,
            crate::f2::agg::sink::core::sift_r3_rs_pull_unit(ptr, part, first, n),
        )
    },
    sift_rs_map_preagg_begin: |u, out, err| unsafe {
        sift_pg_base::guard::result_to_status(
            err,
            crate::f2::agg::map::cover::lifecycle::sift_rs_map_preagg_begin(u).map(|v| {
                sift_pg_base::guard::write_opt(out, v);
            }),
        )
    },
    sift_rs_map_preagg_cover: |m, snap, skip_out, nskip_out, ret_out, err| unsafe {
        sift_pg_base::guard::result_to_status(
            err,
            crate::f2::agg::map::cover::sift_rs_map_preagg_cover(m, snap).map(|(skip, nskip, ret)| {
                sift_pg_base::guard::write_opt(skip_out, skip);
                sift_pg_base::guard::write_opt(nskip_out, nskip);
                sift_pg_base::guard::write_opt(ret_out, ret);
            }),
        )
    },
    sift_rs_map_preagg_end: |m, err| unsafe {
        sift_pg_base::guard::result_to_status(err, crate::f2::agg::map::cover::lifecycle::sift_rs_map_preagg_end(m))
    },
    sift_rs_map_preagg_try_granule: crate::f2::agg::map::cover::sift_rs_mc_try_granule,
    sift_rs_par_run: sift_pg_runtime::csys::par_morsel::sift_rs_par_run,
    sift_rs_r3_cache_adopt_in: sift_pg_runtime::crt::cachebudget_ops::sift_rs_r3_cache_adopt_in,
    sift_rs_r3_cache_commit: sift_pg_runtime::crt::cachebudget_evict::sift_rs_r3_cache_commit,
    sift_rs_r3_cache_room: sift_pg_runtime::crt::cachebudget_evict::sift_rs_r3_cache_room,
    sift_rs_r3_mem_init: |t, name, parent_cx, create_child, cls, nparticipants, noperators, err| unsafe {
        sift_pg_runtime::crt::memtrack::sift_rs_r3_mem_init(sift_pg_runtime::crt::memtrack::SiftRsR3MemInitArgs {
            t,
            name,
            parent_cx,
            create_child,
            cls,
            nparticipants,
            noperators,
            err,
        })
    },
    sift_snap_vis_bytes: sift_pg_runtime::root::vis_snapkey::sift_snap_vis_bytes,
    sift_snap_vis_copy: sift_pg_runtime::root::vis_snapkey::sift_snap_vis_copy,
    sift_snap_vis_equal: sift_pg_runtime::root::vis_snapkey::sift_snap_vis_equal,
    sift_vacuum_maint_snap: sift_pg_runtime::maint::vacuum::sift_vacuum_maint_snap,
    sift_vacuum_rewrite_cap: sift_pg_runtime::maint::vacuum::sift_vacuum_rewrite_cap,
    sift_vacuum_snapshot_blocked: sift_pg_runtime::maint::vacuum::sift_vacuum_snapshot_blocked,
    sift_worker_paced: sift_pg_runtime::crt::worker::sift_worker_paced,
    sift_xid_cache_init: sift_pg_runtime::crt::xid_cache::sift_xid_cache_init,
    sift_xid_horizon_init: sift_pg_runtime::crt::xid_cache::sift_xid_horizon_init,
    sift_xid_horizon_status: sift_pg_runtime::crt::xid_cache::sift_xid_horizon_status,
    vqual_compile_inner: |spec, o, err| unsafe {
        match crate::f2::agg::preagg::core::pred_vqual::vqual_compile_inner(spec.cast(), o) {
            Ok(v) => v.cast(),
            Err(e) => {
                let _ = sift_pg_base::guard::write_error(err, &e);
                core::ptr::null_mut()
            }
        }
    },
};
pub(crate) fn register() {
    register_host(&TABLE);
}
