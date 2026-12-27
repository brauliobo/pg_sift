use sift_pg_agg_exec::host::PlanIrHooks;
pub const PLAN_IR: PlanIrHooks = PlanIrHooks {
    #[cfg(feature = "host-pg")]
    sift_agg_star_reads: crate::agg::plan::ir::emit_cost::sift_agg_star_reads,
    sift_agg_refusal_row: crate::agg::plan::ir::shape_refuse::sift_agg_refusal_row,
    sift_shape_datebin: crate::agg::plan::ir::shape_refuse::sift_shape_datebin,
    sift_shape_winx: |a0| unsafe { crate::agg::plan::ir::shape_refuse::sift_shape_winx(a0.cast()) },
};
