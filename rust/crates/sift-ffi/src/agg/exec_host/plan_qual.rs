//! plan targets of the aggregate executor's host table.

use sift_pg_agg_exec::host::PlanQualHooks;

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
    sift_agg_source_over_quals: crate::agg::plan::qual::exports::sift_agg_source_over_quals,
    #[cfg(feature = "host-pg")]
    sift_agg_split_quals: crate::agg::plan::qual::exports::sift_agg_split_quals,
    #[cfg(feature = "host-pg")]
    sift_agg_split_quals_columns: crate::agg::plan::qual::exports::sift_agg_split_quals_columns,
    #[cfg(feature = "host-pg")]
    sift_agg_bind_params: crate::agg::plan::qual::granule_bounds::sift_agg_bind_params,
};
