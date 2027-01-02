use sift_pg_agg_exec::host::PlanNodeHooks;
pub const PLAN_NODE: PlanNodeHooks = PlanNodeHooks {
    #[cfg(feature = "host-pg")]
    arm_state: crate::agg::plan::node::arm_state,
    #[cfg(feature = "host-pg")]
    arm_scan: crate::agg::plan::node::arm_scan,
    #[cfg(feature = "host-pg")]
    arm_tree: crate::agg::plan::node::arm_tree,
    #[cfg(feature = "host-pg")]
    arm_details: crate::agg::plan::node::arm_details,
    #[cfg(feature = "host-pg")]
    scan_plan_qual: crate::agg::plan::node::scan_plan_qual,
    #[cfg(feature = "host-pg")]
    exec_agg_bind_params: crate::agg::plan::node::callbacks::exec_agg_bind_params,
    #[cfg(feature = "host-pg")]
    sift_rs_col_scan_opfamily_clause: crate::agg::plan::node::col_scan::sift_rs_col_scan_opfamily_clause,
    #[cfg(feature = "host-pg")]
    sift_agg_key_generic: crate::agg::plan::node::datum::sift_agg_key_generic,
    #[cfg(feature = "host-pg")]
    sift_agg_native_datum: crate::agg::plan::node::datum::sift_agg_native_datum,
    #[cfg(feature = "host-pg")]
    sift_agg_vec_datum: crate::agg::plan::node::datum::sift_agg_vec_datum,
    #[cfg(feature = "host-pg")]
    sift_agg_numeric_from_words: crate::agg::plan::node::datum::sift_agg_numeric_from_words,
    #[cfg(feature = "host-pg")]
    sift_agg_numeric_nan: crate::agg::plan::node::datum::sift_agg_numeric_nan,
    #[cfg(feature = "host-pg")]
    sift_agg_refuse_nan: crate::agg::plan::node::datum::sift_agg_refuse_nan,
    #[cfg(feature = "host-pg")]
    sift_agg_result_vec_type: crate::agg::plan::node::datum::sift_agg_result_vec_type,
    #[cfg(feature = "host-pg")]
    sift_agg_type_native: crate::agg::plan::node::datum::sift_agg_type_native,
    #[cfg(feature = "host-pg")]
    sift_agg_vec_type_of: crate::agg::plan::node::datum::sift_agg_vec_type_of,
    #[cfg(feature = "host-pg")]
    sift_agg_deparse_planning: crate::agg::plan::node::explain::sift_agg_deparse_planning,
    #[cfg(feature = "host-pg")]
    sift_agg_explain_grouping: |spec, keys, es| crate::agg::plan::node::explain::explain_grouping_res(spec, keys, es),
    #[cfg(feature = "host-pg")]
    sift_agg_explain_parallel_strategy: crate::agg::plan::node::explain_parallel::sift_agg_explain_parallel_strategy,
    #[cfg(feature = "host-pg")]
    sift_agg_explain: crate::agg::plan::node::explain_stats::sift_agg_explain,
    #[cfg(feature = "host-pg")]
    sift_agg_agg_linear: crate::agg::plan::node::misc::sift_agg_agg_linear,
    #[cfg(feature = "host-pg")]
    sift_agg_fifo_close: crate::agg::plan::node::misc::sift_agg_fifo_close,
    #[cfg(feature = "host-pg")]
    sift_agg_fifo_open: crate::agg::plan::node::misc::sift_agg_fifo_open,
    #[cfg(feature = "host-pg")]
    sift_agg_fifo_put: crate::agg::plan::node::misc::sift_agg_fifo_put,
    #[cfg(feature = "host-pg")]
    sift_agg_fifo_get: crate::agg::plan::node::misc::sift_agg_fifo_get,
    #[cfg(feature = "host-pg")]
    sift_agg_fifo_clear: crate::agg::plan::node::misc::sift_agg_fifo_clear,
    #[cfg(feature = "host-pg")]
    sift_agg_explain_stream_keys: crate::agg::plan::node::explain::sift_agg_explain_stream_keys,
    #[cfg(feature = "host-pg")]
    sift_agg_rescan_propagate: sift_pg_agg_plan::ile::keys_src::sift_agg_rescan_propagate,
    #[cfg(feature = "host-pg")]
    sift_agg_vexpr_compile: |cxt, e, relid, params, inp, out| unsafe {
        crate::agg::plan::expr::lower::sift_agg_vexpr_compile(
            cxt,
            e,
            relid,
            params,
            inp,
            out.map(|o| &mut *core::ptr::from_mut(o).cast()),
        )
    },
    #[cfg(feature = "host-pg")]
    sift_agg_card_groups: |r, l, ix, v, g, rw| {
        crate::agg::plan::pb::exports::sift_agg_card_groups(
            r,
            l,
            ix,
            v.and_then(|p| unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(p.as_ptr().cast()) }),
            g,
            rw,
        )
    },
    #[cfg(feature = "host-pg")]
    sift_agg_open_cost: crate::agg::plan::pb::exports::card::sift_agg_open_cost,
    #[cfg(feature = "host-pg")]
    gen_agg_transfn_offset: crate::agg::plan::s1::exec::gen_agg_transfn_offset,
    #[cfg(feature = "host-pg")]
    pipe_is_pure: crate::agg::plan::node::pipe::exports::pipe_is_pure,
    #[cfg(feature = "host-pg")]
    sift_agg_vec_col: crate::agg::plan::node::pipe::exports::sift_agg_vec_col,
    #[cfg(feature = "host-pg")]
    sift_agg_vec_fclause: crate::agg::plan::node::pipe::exports::sift_agg_vec_fclause,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_agg_choose_workers_test: |input, sel, is_preagg, is_streaming, fixed, max_w, startup, total| unsafe {
        crate::agg::plan::pb::core::sift_agg_choose_workers(
            Some(&*core::ptr::from_ref(input).cast()),
            sel,
            is_preagg,
            is_streaming,
            fixed,
            max_w,
            Some(startup),
            Some(total),
        )
    },
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    zone_open_session: || unsafe {
        core::ptr::NonNull::new(
            crate::sys::root::zoneoff::zone_open(
                sift_pg_base::pg::externs::CurrentMemoryContext,
                sift_pg_base::sys::pg::session_timezone.cast(),
            )
            .cast(),
        )
    },
};
