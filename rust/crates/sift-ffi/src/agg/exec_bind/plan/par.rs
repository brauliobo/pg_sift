use sift_pg_agg_exec::host::PlanParHooks;
pub const PLAN_PAR: PlanParHooks = PlanParHooks {
    #[cfg(feature = "host-pg")]
    par_arena_full: crate::agg::plan::par::compute::par_arena_full,
    #[cfg(feature = "host-pg")]
    par_rows_array: |a0, a1, a2, a3| unsafe {
        crate::agg::plan::par::compute::par_rows_array(a0, a1, a2, a3).cast()
    },
    #[cfg(feature = "host-pg")]
    par_serial: crate::agg::plan::par::compute::par_serial,
    #[cfg(feature = "host-pg")]
    sift_rs_par_affine_holds: crate::agg::plan::par::compute::sift_rs_par_affine_holds,
    #[cfg(feature = "host-pg")]
    sift_rs_par_arenas_size: crate::agg::plan::par::compute::sift_rs_par_arenas_size,
    #[cfg(feature = "host-pg")]
    sift_rs_par_cmp_commute: crate::agg::plan::par::compute::sift_rs_par_cmp_commute,
    #[cfg(feature = "host-pg")]
    sift_rs_par_distinct_sizes: |kw_raw, kstr, vstr, nsum, nmm, groups_est, rows, nthreads, sz| unsafe {
        crate::agg::plan::par::compute::sift_rs_par_distinct_sizes(
            crate::agg::plan::par::compute::SiftRsParDistinctSizesArgs {
                kw_raw,
                kstr,
                vstr,
                nsum,
                nmm,
                groups_est,
                rows,
                nthreads,
                sz,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_rs_par_group_sizes: |nk,
                              nsum,
                              strs_mask,
                              nleaves,
                              topk,
                              word_rec_size,
                              slot_words,
                              groups_est,
                              rows,
                              nthreads,
                              sz| unsafe {
        crate::agg::plan::par::compute::sift_rs_par_group_sizes(
            crate::agg::plan::par::compute::SiftRsParGroupSizesArgs {
                nk,
                nsum,
                strs_mask,
                nleaves,
                topk,
                word_rec_size,
                slot_words,
                groups_est,
                rows,
                nthreads,
                sz,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_rs_par_rows_sizes: crate::agg::plan::par::compute::sift_rs_par_rows_sizes,
    #[cfg(feature = "host-pg")]
    sift_rs_par_star_sel: crate::agg::plan::par::compute::sift_rs_par_star_sel,
    #[cfg(feature = "host-pg")]
    sift_rs_par_star_slice: |a0, a1, a2, a3, a4, a5, a6| unsafe {
        crate::agg::plan::par::compute::sift_rs_par_star_slice(a0, a1.cast(), a2, a3, a4, a5, a6)
    },
    #[cfg(feature = "host-pg")]
    sift_rs_pin_arenas_fit: |has_strs,
                             words,
                             rows,
                             out_rec,
                             scratch_bytes,
                             nthreads,
                             state_out,
                             sink_out| unsafe {
        crate::agg::plan::par::compute::sift_rs_pin_arenas_fit(
            crate::agg::plan::par::compute::SiftRsPinArenasFitArgs {
                has_strs,
                words,
                rows,
                out_rec,
                scratch_bytes,
                nthreads,
                state_out,
                sink_out,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_rs_pin_fit_threads: crate::agg::plan::par::compute::sift_rs_pin_fit_threads,
    #[cfg(feature = "host-pg")]
    sift_agg_par_count_distinct: crate::agg::plan::par::coord::sift_agg_par_count_distinct,
    #[cfg(feature = "host-pg")]
    sift_agg_par_strategy_name: crate::agg::plan::par::coord::sift_agg_par_strategy_name,
    #[cfg(feature = "host-pg")]
    sift_rs_par_add_u64s: crate::agg::plan::par::coord::sift_rs_par_add_u64s,
    #[cfg(feature = "host-pg")]
    sift_rs_par_chunk_budget: |rows,
                               groups_est,
                               nparticipants,
                               radix_nparts,
                               naggs,
                               nkeys,
                               ndist,
                               lean_dist,
                               rec_hdr_size,
                               dist_rec_size,
                               agg_acc_size,
                               hash_mem_limit| {
        crate::agg::plan::par::coord::sift_rs_par_chunk_budget(
            crate::agg::plan::par::coord::SiftRsParChunkBudgetArgs {
                rows,
                groups_est,
                nparticipants,
                radix_nparts,
                naggs,
                nkeys,
                ndist,
                lean_dist,
                rec_hdr_size,
                dist_rec_size,
                agg_acc_size,
                hash_mem_limit,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_rs_par_ht_growth: crate::agg::plan::par::coord::sift_rs_par_ht_growth,
    #[cfg(feature = "host-pg")]
    sift_rs_par_local_cap: crate::agg::plan::par::coord::sift_rs_par_local_cap,
    #[cfg(feature = "host-pg")]
    sift_rs_par_plain_set_hash: crate::agg::plan::par::coord::sift_rs_par_plain_set_hash,
    #[cfg(feature = "host-pg")]
    sift_rs_par_scope_mergeable: crate::agg::plan::par::coord::sift_rs_par_scope_mergeable,
    #[cfg(feature = "host-pg")]
    sift_rs_par_share: crate::agg::plan::par::coord::sift_rs_par_share,
    #[cfg(feature = "host-pg")]
    sift_rs_par_unit_excluded: |active,
                                known,
                                worst_null,
                                nulls_first,
                                ties,
                                desc,
                                best_val,
                                bound_val,
                                zone_ordered,
                                stop_out| unsafe {
        crate::agg::plan::par::coord::sift_rs_par_unit_excluded(
            crate::agg::plan::par::coord::SiftRsParUnitExcludedArgs {
                active,
                known,
                worst_null,
                nulls_first,
                ties,
                desc,
                best_val,
                bound_val,
                zone_ordered,
                stop_out,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_rs_par_zone_bound_type: crate::agg::plan::par::coord::sift_rs_par_zone_bound_type,
    #[cfg(feature = "host-pg")]
    sift_rs_par_gather_rows: crate::agg::plan::par::path_cost::sift_rs_par_gather_rows,
    #[cfg(feature = "host-pg")]
    sift_rs_par_granule_worker_budget:
        crate::agg::plan::par::path_cost::sift_rs_par_granule_worker_budget,
    #[cfg(feature = "host-pg")]
    sift_rs_par_parallel_ms: |scan_ms,
                              rows,
                              groups_raw,
                              pairs,
                              nkeys,
                              values,
                              nworkers,
                              par_setup_cost,
                              par_tuple_cost| {
        crate::agg::plan::par::path_cost::sift_rs_par_parallel_ms(
            crate::agg::plan::par::path_cost::SiftRsParParallelMsArgs {
                scan_ms,
                rows,
                groups_raw,
                pairs,
                nkeys,
                values,
                nworkers,
                par_setup_cost,
                par_tuple_cost,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_rs_par_participants: crate::agg::plan::par::path_cost::sift_rs_par_participants,
    #[cfg(feature = "host-pg")]
    sift_rs_par_pick_workers: |serial_ms,
                               scan_ms,
                               rows,
                               groups_raw,
                               pairs,
                               nkeys,
                               values,
                               max_by_granules,
                               par_setup_cost,
                               par_tuple_cost| {
        crate::agg::plan::par::path_cost::sift_rs_par_pick_workers(
            crate::agg::plan::par::path_cost::SiftRsParPickWorkersArgs {
                serial_ms,
                scan_ms,
                rows,
                groups_raw,
                pairs,
                nkeys,
                values,
                max_by_granules,
                par_setup_cost,
                par_tuple_cost,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_rs_par_threads_share: crate::agg::plan::par::path_cost::sift_rs_par_threads_share,
    #[cfg(feature = "host-pg")]
    sift_rs_par_total_cost: crate::agg::plan::par::path_cost::sift_rs_par_total_cost,
    #[cfg(feature = "host-pg")]
    sift_rs_dist_fill_value: |rec, rlen, flags, slot, hash, value, mask, prefix, plen| unsafe {
        crate::agg::plan::par::radix::sift_rs_dist_fill_value(
            crate::agg::plan::par::radix::SiftRsDistFillValueArgs {
                rec,
                rlen,
                flags,
                slot,
                hash,
                value,
                mask,
                prefix,
                plen,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_rs_dist_value_head: crate::agg::plan::par::radix::sift_rs_dist_value_head,
    #[cfg(feature = "host-pg")]
    sift_rs_par_budget_chunks: crate::agg::plan::par::radix::sift_rs_par_budget_chunks,
    #[cfg(feature = "host-pg")]
    sift_rs_par_coord_size: crate::agg::plan::par::radix::sift_rs_par_coord_size,
    #[cfg(feature = "host-pg")]
    sift_rs_par_coord_size_custom: crate::agg::plan::par::radix::sift_rs_par_coord_size_custom,
    #[cfg(feature = "host-pg")]
    sift_rs_par_dist_lean_aggs: |a0| unsafe {
        crate::agg::plan::par::radix::sift_rs_par_dist_lean_aggs(a0.cast())
    },
    #[cfg(feature = "host-pg")]
    sift_rs_par_mq_size_for: crate::agg::plan::par::radix::sift_rs_par_mq_size_for,
    #[cfg(feature = "host-pg")]
    sift_rs_par_stage_cap: crate::agg::plan::par::radix::sift_rs_par_stage_cap,
    #[cfg(feature = "host-pg")]
    sift_rs_radix_reserve_fast: crate::agg::plan::par::radix::sift_rs_radix_reserve_fast,
    #[cfg(feature = "host-pg")]
    sift_rs_radix_take_chunk: crate::agg::plan::par::radix::sift_rs_radix_take_chunk,
    #[cfg(feature = "host-pg")]
    sift_rs_par_win_budget: |work_mem_kb,
                             max_alloc_size,
                             nslots,
                             n_ord,
                             nfuncs,
                             nargs,
                             win_val_size,
                             serial_col_bytes,
                             serial_row_out,
                             max_part_out,
                             row_bytes_out,
                             budget_out,
                             target_out| unsafe {
        crate::agg::plan::par::window::sift_rs_par_win_budget(
            crate::agg::plan::par::window::SiftRsParWinBudgetArgs {
                work_mem_kb,
                max_alloc_size,
                nslots,
                n_ord,
                nfuncs,
                nargs,
                win_val_size,
                serial_col_bytes,
                serial_row_out,
                max_part_out,
                row_bytes_out,
                budget_out,
                target_out,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_rs_par_win_cell_of: crate::agg::plan::par::window::sift_rs_par_win_cell_of,
    #[cfg(feature = "host-pg")]
    sift_rs_par_win_col_type: crate::agg::plan::par::window::sift_rs_par_win_col_type,
    #[cfg(feature = "host-pg")]
    sift_rs_par_win_elem_size: crate::agg::plan::par::window::sift_rs_par_win_elem_size,
    #[cfg(feature = "host-pg")]
    sift_rs_par_win_seal_col: crate::agg::plan::par::window::sift_rs_par_win_seal_col,
    #[cfg(feature = "host-pg")]
    sift_rs_par_win_vec_cell: crate::agg::plan::par::window::sift_rs_par_win_vec_cell,
};
