use sift_pg_agg_exec::host::PlanPbHooks;
#[cfg(feature = "host-pg")]
use sift_pg_base::pg::borrow::PgRef;
pub const PLAN_PB: PlanPbHooks = PlanPbHooks {
    #[cfg(feature = "host-pg")]
    sift_agg_topk_offset_cost: crate::agg::plan::pb::cost_scan::sift_agg_topk_offset_cost,
    #[cfg(feature = "host-pg")]
    sift_agg_arm_priced: crate::agg::plan::pb::exports::sift_agg_arm_priced,
    #[cfg(feature = "host-pg")]
    sift_agg_arm_refused_by: crate::agg::plan::pb::exports::sift_agg_arm_refused_by,
    #[cfg(feature = "host-pg")]
    sift_agg_arm_used: crate::agg::plan::pb::exports::sift_agg_arm_used,
    #[cfg(feature = "host-pg")]
    sift_agg_group_exprs_of: crate::agg::plan::pb::exports::sift_agg_group_exprs_of,
    #[cfg(feature = "host-pg")]
    sift_agg_group_spill_cost: crate::agg::plan::pb::exports::sift_agg_group_spill_cost,
    #[cfg(feature = "host-pg")]
    sift_agg_kind_takes: crate::agg::plan::pb::exports::sift_agg_kind_takes,
    #[cfg(feature = "host-pg")]
    sift_agg_normal_cost: crate::agg::plan::pb::exports::sift_agg_normal_cost,
    #[cfg(feature = "host-pg")]
    sift_agg_plan_base_relids: crate::agg::plan::pb::exports::sift_agg_plan_base_relids,
    #[cfg(feature = "host-pg")]
    sift_agg_refuse: crate::agg::plan::pb::exports::sift_agg_refuse,
    #[cfg(feature = "host-pg")]
    sift_text_qual_of: crate::agg::plan::pb::exports::sift_text_qual_of,
    #[cfg(feature = "host-pg")]
    sift_agg_base_lead_att: crate::agg::plan::pb::exports::card::sift_agg_base_lead_att,
    #[cfg(feature = "host-pg")]
    sift_agg_clause_prune: crate::agg::plan::pb::exports::card::sift_agg_clause_prune,
    #[cfg(feature = "host-pg")]
    sift_agg_quals_sel: crate::agg::plan::pb::exports::card::sift_agg_quals_sel,
    #[cfg(feature = "host-pg")]
    sift_agg_star_scan_keys: crate::agg::plan::pb::exports::card::sift_agg_star_scan_keys,
    #[cfg(feature = "host-pg")]
    sift_agg_table_prune: crate::agg::plan::pb::exports::card::sift_agg_table_prune,
    #[cfg(feature = "host-pg")]
    sift_agg_two_dim_cost: crate::agg::plan::pb::exports::card::sift_agg_two_dim_cost,
    #[cfg(feature = "host-pg")]
    sift_agg_two_shared_savings: crate::agg::plan::pb::exports::card::sift_agg_two_shared_savings,
    #[cfg(feature = "host-pg")]
    sift_agg_var_clustered: crate::agg::plan::pb::exports::card::sift_agg_var_clustered,
    #[cfg(feature = "host-pg")]
    sift_agg_win_compatible_order: |a0, a1, a2| unsafe {
        crate::agg::plan::pb::exports::join::sift_agg_win_compatible_order(a0, a1, PgRef::from_raw(a2.cast()))
    },
    #[cfg(feature = "host-pg")]
    sift_agg_win_frame: |a0, a1, a2, a3| unsafe {
        crate::agg::plan::pb::exports::join::sift_agg_win_frame(
            PgRef::from_raw(a0),
            PgRef::from_raw(a1.cast()),
            PgRef::from_raw(a2.cast()),
            PgRef::from_raw(a3.cast()),
        )
    },
    #[cfg(feature = "host-pg")]
    sift_agg_win_rolling_frame: |a0, a1| unsafe {
        crate::agg::plan::pb::exports::join::sift_agg_win_rolling_frame(PgRef::from_raw(a0), PgRef::from_raw(a1.cast()))
    },
    #[cfg(feature = "host-pg")]
    sift_agg_window_alloc: |a0, a1, a2, a3| unsafe {
        crate::agg::plan::pb::exports::join::sift_agg_window_alloc(PgRef::from_raw(a0.cast()), a1, a2, a3)
    },
    #[cfg(feature = "host-pg")]
    sift_agg_window_datum: |a0, a1, a2| unsafe {
        crate::agg::plan::pb::exports::join::sift_agg_window_datum(
            PgRef::from_raw(a0.cast()),
            a1,
            PgRef::from_raw(a2.cast()),
        )
    },
    #[cfg(feature = "host-pg")]
    sift_agg_window_open: |a0, a1, a2, a3, a4, a5| unsafe {
        crate::agg::plan::pb::exports::join::sift_agg_window_open(
            a0,
            PgRef::from_raw(a1.cast()),
            a2,
            PgRef::from_raw(a3.cast()),
            PgRef::from_raw(a4.cast()),
            PgRef::from_raw(a5.cast()),
        )
        .cast()
    },
    #[cfg(feature = "host-pg")]
    sift_agg_window_step: |a0| unsafe {
        crate::agg::plan::pb::exports::join::sift_agg_window_step(PgRef::from_raw(a0.cast()))
    },
    #[cfg(feature = "host-pg")]
    sift_datebin_raise: crate::agg::plan::pb::exports::join::sift_datebin_raise,
    #[cfg(feature = "host-pg")]
    sift_numavg_datum: |a0| unsafe {
        crate::agg::plan::pb::exports::join::sift_numavg_datum(PgRef::from_raw(a0.cast()))
    },
    #[cfg(feature = "host-pg")]
    sift_text_qual_holds: crate::agg::plan::pb::misc::sift_text_qual_holds,
    #[cfg(feature = "host-pg")]
    sift_agg_fetch_cost: crate::agg::plan::pb::read::sift_agg_fetch_cost,
};
