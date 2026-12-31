use sift_pg_agg_exec::host::PlanRewritesHooks;
pub const PLAN_REWRITES: PlanRewritesHooks = PlanRewritesHooks {
    #[cfg(feature = "host-pg")]
    sift_agg_add_path: crate::agg::plan::rewrites::path_build::sift_agg_add_path,
    #[cfg(feature = "host-pg")]
    sift_agg_explain_count: crate::agg::plan::rewrites::path_build::sift_agg_explain_count,
    #[cfg(feature = "host-pg")]
    sift_agg_explain_index: crate::agg::plan::rewrites::path_build::sift_agg_explain_index,
    #[cfg(feature = "host-pg")]
    sift_agg_make_parallel_path: crate::agg::plan::rewrites::path_build::sift_agg_make_parallel_path,
    #[cfg(feature = "host-pg")]
    sift_agg_make_path: crate::agg::plan::rewrites::path_build::sift_agg_make_path,
    #[cfg(feature = "host-pg")]
    sift_agg_collect_params: crate::agg::plan::rewrites::path_build::collect_params_impl,
    #[cfg(feature = "host-pg")]
    sift_agg_plan_scan: crate::agg::plan::rewrites::path_build::sift_agg_plan_scan,
    #[cfg(feature = "host-pg")]
    sift_agg_postgres_serial_path: |a0, a1, a2, a3, a4, a5| unsafe {
        crate::agg::plan::rewrites::path_build::sift_agg_postgres_serial_path(
            a0,
            a1,
            a2.cast(),
            a3.cast(),
            a4.cast(),
            a5,
        )
        .cast()
    },
    #[cfg(feature = "host-pg")]
    sift_agg_price_distinct_sorts: |a0, a1| unsafe {
        crate::agg::plan::rewrites::path_build::sift_agg_price_distinct_sorts(a0, a1.cast())
    },
    #[cfg(feature = "host-pg")]
    sift_agg_scan_tlist: crate::agg::plan::rewrites::path_build::sift_agg_scan_tlist,
    #[cfg(feature = "host-pg")]
    sift_agg_stage_target: crate::agg::plan::rewrites::path_build::sift_agg_stage_target,
    #[cfg(feature = "host-pg")]
    sift_agg_group_methods: crate::agg::plan::rewrites::plan::sift_agg_group_methods,
};
