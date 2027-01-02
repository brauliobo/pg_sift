use sift_pg_agg_exec::host::PlanNodeHooks;
#[cfg(feature = "host-pg")]
use sift_pg_base::pg::borrow::PgRef;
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
    exec_agg_bind_params: |a0| unsafe {
        crate::agg::plan::node::callbacks::exec_agg_bind_params(PgRef::from_raw(a0.cast()))
    },
    #[cfg(feature = "host-pg")]
    sift_rs_col_scan_opfamily_clause: |a0, a1, a2, a3| unsafe {
        crate::agg::plan::node::col_scan::sift_rs_col_scan_opfamily_clause(
            PgRef::from_raw(a0),
            PgRef::from_raw(a1),
            PgRef::from_raw(a2.cast()),
            a3,
        )
    },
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
