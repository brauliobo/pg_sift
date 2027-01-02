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
    exec_agg_bind_params: crate::agg::plan::node::callbacks::exec_agg_bind_params,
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
    sift_agg_fifo_open: |f, cx| unsafe {
        crate::agg::plan::node::misc::sift_agg_fifo_open(PgRef::from_raw(f), PgRef::from_raw(cx));
    },
    #[cfg(feature = "host-pg")]
    sift_agg_fifo_put: |f, desc, values, isnull| unsafe {
        crate::agg::plan::node::misc::sift_agg_fifo_put(
            PgRef::from_raw(f),
            PgRef::from_raw(desc),
            PgRef::from_raw(values.cast_mut()),
            PgRef::from_raw(isnull.cast_mut()),
        );
    },
    #[cfg(feature = "host-pg")]
    sift_agg_fifo_get: |f, slot| unsafe {
        crate::agg::plan::node::misc::sift_agg_fifo_get(PgRef::from_raw(f), PgRef::from_raw(slot))
            .map_or(core::ptr::null_mut(), PgRef::as_ptr)
    },
    #[cfg(feature = "host-pg")]
    sift_agg_fifo_clear: |f| unsafe {
        crate::agg::plan::node::misc::sift_agg_fifo_clear(PgRef::from_raw(f));
    },
    #[cfg(feature = "host-pg")]
    sift_agg_explain_stream_keys: |ints, keys, es| unsafe {
        crate::agg::plan::node::explain::sift_agg_explain_stream_keys(
            PgRef::from_raw(ints),
            PgRef::from_raw(keys),
            PgRef::from_raw(es),
        );
    },
    #[cfg(feature = "host-pg")]
    sift_agg_rescan_propagate: |node| unsafe {
        sift_pg_agg_plan::ile::keys_src::sift_agg_rescan_propagate(PgRef::from_raw(node.cast()));
    },
    #[cfg(feature = "host-pg")]
    sift_agg_vexpr_compile: |cxt, e, relid, params, inp, out| unsafe {
        crate::agg::plan::expr::lower::sift_agg_vexpr_compile(
            PgRef::from_raw(cxt),
            PgRef::from_raw(e.cast_mut()),
            relid,
            PgRef::from_raw(params),
            inp.as_mut(),
            if out.is_null() { None } else { Some(&mut *out.cast()) },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_agg_card_groups: |r, l, ix, v, g, rw| unsafe {
        crate::agg::plan::pb::exports::sift_agg_card_groups(
            PgRef::from_raw(r),
            PgRef::from_raw(l),
            PgRef::from_raw(ix),
            PgRef::from_raw(v.cast()),
            sift_pg_base::pg::borrow::PgListRef::from_raw(g.cast()),
            rw,
        )
    },
    #[cfg(feature = "host-pg")]
    sift_agg_open_cost: |r, l, s, ri, tb| unsafe {
        crate::agg::plan::pb::exports::card::sift_agg_open_cost(PgRef::from_raw(r), PgRef::from_raw(l), s, ri, tb)
    },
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
