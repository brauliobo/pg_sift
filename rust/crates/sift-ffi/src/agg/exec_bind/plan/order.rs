use sift_pg_agg_exec::host::PlanOrderHooks;
pub const PLAN_ORDER: PlanOrderHooks = PlanOrderHooks {
    #[cfg(feature = "host-pg")]
    sift_bsort_bytes_cmp: crate::agg::plan::order::bsort::sift_bsort_bytes_cmp,
    #[cfg(feature = "host-pg")]
    sift_bsort_end: crate::agg::plan::order::bsort::sift_bsort_end,
    #[cfg(feature = "host-pg")]
    sift_bsort_set_bound: crate::agg::plan::order::bsort::sift_bsort_set_bound,
    #[cfg(feature = "host-pg")]
    sift_bsort_spilled_bytes: crate::agg::plan::order::bsort::sift_bsort_spilled_bytes,
    #[cfg(feature = "host-pg")]
    sift_rs_bsort_begin_raw: |parent, budget, bound, random_access, parallel_safe, cmp, cmp_arg, out, err| unsafe {
        match crate::agg::plan::order::bsort::sift_rs_bsort_begin_raw(
            crate::agg::plan::order::bsort::SiftRsBsortBeginRawArgs {
                parent: parent.cast(),
                budget,
                bound,
                random_access,
                parallel_safe,
                cmp,
                cmp_arg: cmp_arg.cast(),
                out: &mut *out,
            },
        ) {
            Ok(()) => sift_abi::SiftStatus::Ok,
            Err(e) => sift_pg_base::guard::write_error(err, &e),
        }
    },
    #[cfg(feature = "host-pg")]
    sift_rs_bsort_finish: crate::agg::plan::order::bsort::sift_rs_bsort_finish,
    #[cfg(feature = "host-pg")]
    sift_rs_bsort_put_bytes: crate::agg::plan::order::bsort::sift_rs_bsort_put_bytes,
    #[cfg(feature = "host-pg")]
    sift_rs_bsort_put_raw: crate::agg::plan::order::bsort::sift_rs_bsort_put_raw,
    #[cfg(feature = "host-pg")]
    sift_bsort_begin_raw: crate::agg::plan::order::bsort_cursor::sift_bsort_begin_raw,
    #[cfg(feature = "host-pg")]
    sift_bsort_begin_tuple: crate::agg::plan::order::bsort_cursor::sift_bsort_begin_tuple,
    #[cfg(feature = "host-pg")]
    sift_bsort_finish: crate::agg::plan::order::bsort_cursor::sift_bsort_finish,
    #[cfg(feature = "host-pg")]
    sift_bsort_get_slot: crate::agg::plan::order::bsort_cursor::sift_bsort_get_slot,
    #[cfg(feature = "host-pg")]
    sift_bsort_next_raw: crate::agg::plan::order::bsort_cursor::sift_bsort_next_raw,
    #[cfg(feature = "host-pg")]
    sift_bsort_put_raw: crate::agg::plan::order::bsort_cursor::sift_bsort_put_raw,
    #[cfg(feature = "host-pg")]
    sift_bsort_put_slot: crate::agg::plan::order::bsort_cursor::sift_bsort_put_slot,
    #[cfg(feature = "host-pg")]
    sift_bsort_rescan: crate::agg::plan::order::bsort_cursor::sift_bsort_rescan,
    #[cfg(feature = "host-pg")]
    sift_bsort_skip: crate::agg::plan::order::bsort_cursor::sift_bsort_skip,
    #[cfg(feature = "host-pg")]
    sift_rs_bsort_next_raw: crate::agg::plan::order::bsort_cursor::sift_rs_bsort_next_raw,
    #[cfg(feature = "host-pg")]
    sift_rs_tourn_create: crate::agg::plan::order::tournament_abi::sift_rs_tourn_create,
    #[cfg(feature = "host-pg")]
    sift_rs_tourn_drop: crate::agg::plan::order::tournament_abi::sift_rs_tourn_drop,
    #[cfg(feature = "host-pg")]
    sift_rs_tourn_expand_end: crate::agg::plan::order::tournament_abi::sift_rs_tourn_expand_end,
    #[cfg(feature = "host-pg")]
    sift_rs_tourn_finish: crate::agg::plan::order::tournament_abi::sift_rs_tourn_finish,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_tourn_merge: crate::agg::plan::order::tournament_abi::sift_rs_tourn_merge,
    #[cfg(feature = "host-pg")]
    sift_rs_tourn_next: crate::agg::plan::order::tournament_abi::sift_rs_tourn_next,
    #[cfg(feature = "host-pg")]
    sift_rs_tourn_offer: crate::agg::plan::order::tournament_abi::sift_rs_tourn_offer,
    #[cfg(feature = "host-pg")]
    sift_rs_tourn_page_frontier: crate::agg::plan::order::tournament_abi::sift_rs_tourn_page_frontier,
    #[cfg(feature = "host-pg")]
    sift_rs_tourn_pop_step: crate::agg::plan::order::tournament_abi::sift_rs_tourn_pop_step,
    #[cfg(feature = "host-pg")]
    sift_rs_tourn_progress: crate::agg::plan::order::tournament_abi::sift_rs_tourn_progress,
    #[cfg(feature = "host-pg")]
    sift_rs_tourn_push: |t, kind, part_slot, local_g, part_idx, k0, k1, shared_theta, accepted_out, tokens_out| unsafe {
        crate::agg::plan::order::tournament_abi::sift_rs_tourn_push(
            crate::agg::plan::order::tournament_abi::SiftRsTournPushArgs {
                t,
                kind,
                part_slot,
                local_g,
                part_idx,
                k0,
                k1,
                shared_theta,
                accepted_out,
                tokens_out,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_rs_tourn_rewind: crate::agg::plan::order::tournament_abi::sift_rs_tourn_rewind,
    #[cfg(feature = "host-pg")]
    sift_rs_tourn_stats: crate::agg::plan::order::tournament_abi::sift_rs_tourn_stats,
    #[cfg(feature = "host-pg")]
    sift_rs_tourn_theta: crate::agg::plan::order::tournament_abi::sift_rs_tourn_theta,
    #[cfg(feature = "host-pg")]
    sift_tourn_fits: crate::agg::plan::order::tournament_abi::sift_tourn_fits,
};
