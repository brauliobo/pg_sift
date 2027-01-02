use sift_pg_agg_exec::host::PlanRewritesHooks;
#[cfg(feature = "host-pg")]
use sift_pg_base::pg::borrow::PgRefOpt;

pub const PLAN_REWRITES: PlanRewritesHooks = {
    #[cfg(not(feature = "host-pg"))]
    {
        PlanRewritesHooks {}
    }
    #[cfg(feature = "host-pg")]
    PlanRewritesHooks {
        sift_agg_add_path: crate::agg::plan::rewrites::path_build::sift_agg_add_path,
        sift_agg_explain_count: crate::agg::plan::rewrites::path_build::sift_agg_explain_count,
        sift_agg_explain_index: crate::agg::plan::rewrites::path_build::sift_agg_explain_index,
        sift_agg_make_parallel_path: crate::agg::plan::rewrites::path_build::sift_agg_make_parallel_path,
        sift_agg_make_path: crate::agg::plan::rewrites::path_build::sift_agg_make_path,
        sift_agg_collect_params: |node, out| crate::agg::plan::rewrites::path_build::collect_params_impl(node, out),
        sift_agg_plan_scan: crate::agg::plan::rewrites::path_build::sift_agg_plan_scan,
        sift_agg_postgres_serial_path: |a0, a1, a2, a3, a4, a5| {
            crate::agg::plan::rewrites::path_build::sift_agg_postgres_serial_path(a0, a1, a2, a3, a4, a5)
                .as_ptr()
                .cast()
        },
        sift_agg_price_distinct_sorts: crate::agg::plan::rewrites::path_build::sift_agg_price_distinct_sorts,
        sift_agg_scan_tlist: crate::agg::plan::rewrites::path_build::sift_agg_scan_tlist,
        sift_agg_stage_target: crate::agg::plan::rewrites::path_build::sift_agg_stage_target,
        sift_agg_group_methods: crate::agg::plan::rewrites::plan::sift_agg_group_methods,
    }
};
