use sift_pg_agg_exec::host::PlanNodeHooks;
pub const PLAN_NODE: PlanNodeHooks = PlanNodeHooks {
    #[cfg(feature = "host-pg")]
    arm_state: |a0| crate::agg::plan::node::arm_state(a0.cast()).map(|(x, y)| (x.cast(), y.cast())),
    #[cfg(feature = "host-pg")]
    arm_scan: |a0| crate::agg::plan::node::arm_scan(a0.cast()).map(|(x, y)| (x, y.cast())),
    #[cfg(feature = "host-pg")]
    arm_tree: |a0| crate::agg::plan::node::arm_tree(a0.cast()).map(|(x, y)| (x, y.cast())),
    #[cfg(feature = "host-pg")]
    arm_details: |a0| crate::agg::plan::node::arm_details(a0.cast()),
    #[cfg(feature = "host-pg")]
    group_sort_ref: |a0| crate::agg::plan::node::group_sort_ref(a0.cast()),
    #[cfg(feature = "host-pg")]
    scan_plan_qual: |a0| {
        crate::agg::plan::node::scan_plan_qual(a0.cast()).map(|(x, y)| (x.cast(), y.cast()))
    },
    #[cfg(feature = "host-pg")]
    dimension_path: crate::agg::plan::node::dimension_path,
    #[cfg(feature = "host-pg")]
    projection_context: |a0, a1, a2| {
        crate::agg::plan::node::projection_context(a0, a1.cast(), a2.cast()).map(|p| p.cast())
    },
    #[cfg(feature = "host-pg")]
    exec_agg_bind_params: |a0| unsafe {
        crate::agg::plan::node::callbacks::exec_agg_bind_params(a0.cast())
    },
    #[cfg(feature = "host-pg")]
    sift_rs_col_scan_opfamily_clause: |a0, a1, a2, a3, a4| unsafe {
        crate::agg::plan::node::col_scan::sift_rs_col_scan_opfamily_clause(
            a0,
            a1,
            a2.cast(),
            a3,
            a4,
        )
    },
    #[cfg(feature = "host-pg")]
    sift_agg_key_generic: crate::agg::plan::node::datum::sift_agg_key_generic,
    #[cfg(feature = "host-pg")]
    sift_agg_native_datum: crate::agg::plan::node::datum::sift_agg_native_datum,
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
    sift_agg_explain_grouping: crate::agg::plan::node::explain::sift_agg_explain_grouping,
    #[cfg(feature = "host-pg")]
    sift_agg_explain_parallel_strategy:
        crate::agg::plan::node::explain_parallel::sift_agg_explain_parallel_strategy,
    #[cfg(feature = "host-pg")]
    sift_agg_explain: crate::agg::plan::node::explain_stats::sift_agg_explain,
    #[cfg(feature = "host-pg")]
    sift_rs_gpu_bin_base: crate::agg::plan::node::gpu::sift_rs_gpu_bin_base,
    #[cfg(feature = "host-pg")]
    sift_rs_gpu_build_cpu_rows: |a0, a1, a2, a3| unsafe {
        crate::agg::plan::node::gpu::sift_rs_gpu_build_cpu_rows(a0, a1, a2, a3).cast()
    },
    #[cfg(feature = "host-pg")]
    sift_rs_gpu_cmp_op: crate::agg::plan::node::gpu::sift_rs_gpu_cmp_op,
    #[cfg(feature = "host-pg")]
    sift_rs_gpu_compare_type: crate::agg::plan::node::gpu::sift_rs_gpu_compare_type,
    #[cfg(feature = "host-pg")]
    sift_rs_gpu_cpu_rows_cb: crate::agg::plan::node::gpu::sift_rs_gpu_cpu_rows_cb,
    #[cfg(feature = "host-pg")]
    sift_rs_gpu_dedup_gens: crate::agg::plan::node::gpu::sift_rs_gpu_dedup_gens,
    #[cfg(feature = "host-pg")]
    sift_rs_gpu_device_shape: |gpu_mode,
                               nderive,
                               has_vqual,
                               nsets,
                               nfuncs,
                               naggs,
                               has_jsonqual,
                               all_keys_plain,
                               all_aggs_plain| {
        crate::agg::plan::node::gpu::sift_rs_gpu_device_shape(
            crate::agg::plan::node::gpu::SiftRsGpuDeviceShapeArgs {
                gpu_mode,
                nderive,
                has_vqual,
                nsets,
                nfuncs,
                naggs,
                has_jsonqual,
                all_keys_plain,
                all_aggs_plain,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_rs_gpu_device_topk: |having, topk, ntopk, nkeys, naggs, items, nitems, out| unsafe {
        crate::agg::plan::node::gpu::sift_rs_gpu_device_topk(
            crate::agg::plan::node::gpu::SiftRsGpuDeviceTopkArgs {
                having,
                topk,
                ntopk,
                nkeys,
                naggs,
                items,
                nitems,
                out,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_rs_gpu_drop_cpu_rows: crate::agg::plan::node::gpu::sift_rs_gpu_drop_cpu_rows,
    #[cfg(feature = "host-pg")]
    sift_rs_gpu_in_list_ok: crate::agg::plan::node::gpu::sift_rs_gpu_in_list_ok,
    #[cfg(feature = "host-pg")]
    sift_rs_gpu_is_text: crate::agg::plan::node::gpu::sift_rs_gpu_is_text,
    #[cfg(feature = "host-pg")]
    sift_rs_gpu_slot_of_leaf: crate::agg::plan::node::gpu::sift_rs_gpu_slot_of_leaf,
    #[cfg(feature = "host-pg")]
    sift_rs_gpu_topn_forced: crate::agg::plan::node::gpu::sift_rs_gpu_topn_forced,
    #[cfg(feature = "host-pg")]
    sift_rs_gpu_topn_shape: crate::agg::plan::node::gpu::sift_rs_gpu_topn_shape,
    #[cfg(feature = "host-pg")]
    sift_rs_gpu_vec_type: crate::agg::plan::node::gpu::sift_rs_gpu_vec_type,
    #[cfg(feature = "host-pg")]
    sift_rs_gpu_zone_domain: crate::agg::plan::node::gpu::sift_rs_gpu_zone_domain,
    #[cfg(feature = "host-pg")]
    sift_agg_agg_linear: crate::agg::plan::node::misc::sift_agg_agg_linear,
    #[cfg(feature = "host-pg")]
    sift_agg_fifo_close: |a0| unsafe {
        crate::agg::plan::node::misc::sift_agg_fifo_close(a0.cast())
    },
    #[cfg(feature = "host-pg")]
    pipe_is_pure: |a0, a1| crate::agg::plan::node::pipe::exports::pipe_is_pure(a0, a1.cast()),
    #[cfg(feature = "host-pg")]
    sift_agg_vec_col: crate::agg::plan::node::pipe::exports::sift_agg_vec_col,
    #[cfg(feature = "host-pg")]
    sift_agg_vec_fclause: crate::agg::plan::node::pipe::exports::sift_agg_vec_fclause,
    #[cfg(feature = "host-pg")]
    sift_rs_pipe_run_pure: |a0, a1, a2| unsafe {
        crate::agg::plan::node::pipe::exports::sift_rs_pipe_run_pure(a0, a1.cast(), a2.cast())
    },
    #[cfg(feature = "host-pg")]
    sift_rs_stream_build_spec: |a0, a1| unsafe {
        crate::agg::plan::node::stream::sift_rs_stream_build_spec(a0.cast(), a1)
    },
    #[cfg(feature = "host-pg")]
    sift_rs_stream_upper_paths: |a0| unsafe {
        crate::agg::plan::node::stream::sift_rs_stream_upper_paths(a0.cast())
    },
};
