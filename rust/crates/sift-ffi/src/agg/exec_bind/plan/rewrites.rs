use sift_pg_agg_exec::host::PlanRewritesHooks;
#[cfg(feature = "host-pg")]
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};

pub const PLAN_REWRITES: PlanRewritesHooks = {
    #[cfg(not(feature = "host-pg"))]
    {
        PlanRewritesHooks {}
    }
    #[cfg(feature = "host-pg")]
    // SAFETY: the path hooks borrow their planner objects only for the host call.
    unsafe {
        PlanRewritesHooks {
            sift_agg_add_path: crate::agg::plan::rewrites::path_build::sift_agg_add_path,
            sift_agg_explain_count: crate::agg::plan::rewrites::path_build::sift_agg_explain_count,
            sift_agg_explain_index: crate::agg::plan::rewrites::path_build::sift_agg_explain_index,
            sift_agg_make_parallel_path: crate::agg::plan::rewrites::path_build::sift_agg_make_parallel_path,
            sift_agg_make_path: crate::agg::plan::rewrites::path_build::sift_agg_make_path,
            sift_agg_collect_params: |node, out| crate::agg::plan::rewrites::path_build::collect_params_impl(node, out),
            sift_agg_plan_scan: crate::agg::plan::rewrites::path_build::sift_agg_plan_scan,
            sift_agg_postgres_serial_path: |a0, a1, a2, a3, a4, a5| {
                crate::agg::plan::rewrites::path_build::sift_agg_postgres_serial_path(
                    PgRef::from_raw(a0.cast()),
                    PgRef::from_raw(a1.cast()),
                    PgRef::from_raw(a2.cast()),
                    PgRef::from_raw(a3.cast()),
                    PgRef::from_raw(a4.cast()),
                    a5,
                )
                .as_ptr()
                .cast()
            },
            sift_agg_price_distinct_sorts: |a0, a1| {
                crate::agg::plan::rewrites::path_build::sift_agg_price_distinct_sorts(
                    PgRef::from_raw(a0.cast()),
                    PgRef::from_raw(a1.cast()),
                )
            },
            sift_agg_scan_tlist: crate::agg::plan::rewrites::path_build::sift_agg_scan_tlist,
            sift_agg_stage_target: |root, stage, out| {
                if let (Some(r), Some(o)) = (PgRef::from_raw(root.cast()), PgRef::from_raw(out.cast())) {
                    crate::agg::plan::rewrites::path_build::sift_agg_stage_target(r, stage, o)
                }
            },
            sift_agg_group_methods: crate::agg::plan::rewrites::plan::sift_agg_group_methods,
        }
    }
};
