use sift_pg_agg_exec::host::PlanQualHooks;
#[cfg(feature = "host-pg")]
use sift_pg_base::pg::borrow::PgRef;
pub const PLAN_QUAL: PlanQualHooks = PlanQualHooks {
    #[cfg(feature = "host-pg")]
    sift_agg_bq_filter: crate::agg::plan::qual::exports::sift_agg_bq_filter,
    #[cfg(feature = "host-pg")]
    sift_agg_bq_open: crate::agg::plan::qual::exports::sift_agg_bq_open,
    #[cfg(feature = "host-pg")]
    sift_agg_doc_chain: crate::agg::plan::qual::exports::sift_agg_doc_chain,
    #[cfg(feature = "host-pg")]
    sift_agg_qual_eval_null_test: crate::agg::plan::qual::exports::sift_agg_qual_eval_null_test,
    #[cfg(feature = "host-pg")]
    sift_agg_qual_optional_param: crate::agg::plan::qual::exports::sift_agg_qual_optional_param,
    #[cfg(feature = "host-pg")]
    sift_agg_qual_scankeys: crate::agg::plan::qual::exports::sift_agg_qual_scankeys,
    #[cfg(feature = "host-pg")]
    sift_agg_source_over_quals: |a0, a1, a2, a3| unsafe {
        crate::agg::plan::qual::exports::sift_agg_source_over_quals(a0, a1, a2, PgRef::from_raw(a3.cast()))
    },
    #[cfg(feature = "host-pg")]
    sift_agg_split_quals: |a0, a1, a2, a3, a4, a5, a6| unsafe {
        crate::agg::plan::qual::exports::sift_agg_split_quals(
            a0,
            PgRef::from_raw(a1),
            a2,
            a3,
            a4,
            a5,
            PgRef::from_raw(a6.cast()),
        )
    },
    #[cfg(feature = "host-pg")]
    sift_agg_split_quals_columns: |a0, a1| unsafe {
        crate::agg::plan::qual::exports::sift_agg_split_quals_columns(a0, PgRef::from_raw(a1.cast()))
    },
    #[cfg(feature = "host-pg")]
    sift_agg_bind_params: crate::agg::plan::qual::granule_bounds::sift_agg_bind_params,
};
