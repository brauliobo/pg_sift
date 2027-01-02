use sift_pg_agg_exec::host::PlanPbHooks;
pub const PLAN_PB: PlanPbHooks = PlanPbHooks {
    #[cfg(feature = "host-pg")]
    sift_agg_topk_offset_cost: crate::agg::plan::pb::cost_scan::sift_agg_topk_offset_cost,
    #[cfg(feature = "host-pg")]
    sift_agg_arm_priced: |arm, sc, nm| crate::agg::plan::pb::refuse::arm_priced_spill(arm, 0.0, sc, nm, 0.0, None),
    #[cfg(feature = "host-pg")]
    sift_agg_arm_refused_by: |arm, w, dt| crate::agg::plan::pb::refuse::arm_refused_rs(arm, w, dt, false, 0.0),
    #[cfg(feature = "host-pg")]
    sift_agg_arm_used: crate::agg::plan::pb::exports::sift_agg_arm_used,
    #[cfg(feature = "host-pg")]
    sift_agg_group_exprs_of: crate::agg::plan::pb::core::group_exprs_of_rs,
    #[cfg(feature = "host-pg")]
    sift_agg_group_spill_cost: crate::agg::plan::pb::exports::sift_agg_group_spill_cost,
    #[cfg(feature = "host-pg")]
    sift_agg_kind_takes: crate::agg::plan::pb::exports::sift_agg_kind_takes,
    #[cfg(feature = "host-pg")]
    sift_agg_normal_cost: crate::agg::plan::pb::exports::sift_agg_normal_cost,
    #[cfg(feature = "host-pg")]
    sift_agg_plan_base_relids: crate::agg::plan::pb::exports::sift_agg_plan_base_relids,
    #[cfg(feature = "host-pg")]
    sift_agg_refuse: crate::agg::plan::pb::refuse::agg_refuse_rs,
    #[cfg(feature = "host-pg")]
    sift_text_qual_of: crate::agg::plan::pb::exports::sift_text_qual_of,
    #[cfg(feature = "host-pg")]
    sift_agg_base_lead_att: crate::agg::plan::pb::cost_share::base_lead_att,
    #[cfg(feature = "host-pg")]
    sift_agg_clause_prune: crate::agg::plan::pb::price::clause_prune_rs,
    #[cfg(feature = "host-pg")]
    sift_agg_quals_sel: crate::agg::plan::pb::cost_scan::quals_sel_rs,
    #[cfg(feature = "host-pg")]
    sift_agg_star_scan_keys: crate::agg::plan::pb::exports::card::sift_agg_star_scan_keys,
    #[cfg(feature = "host-pg")]
    sift_agg_table_prune: crate::agg::plan::pb::exports::card::sift_agg_table_prune,
    #[cfg(feature = "host-pg")]
    sift_agg_two_dim_cost: crate::agg::plan::pb::cost_scan::two_dim_cost_rs,
    #[cfg(feature = "host-pg")]
    sift_agg_two_shared_savings: crate::agg::plan::pb::cost_scan::two_shared_savings_rs,
    #[cfg(feature = "host-pg")]
    sift_agg_var_clustered: crate::agg::plan::pb::price::export_var_clustered,
    #[cfg(feature = "host-pg")]
    sift_agg_win_compatible_order: crate::agg::plan::pb::range_win::win_compat_order_rs,
    #[cfg(feature = "host-pg")]
    sift_agg_win_frame: crate::agg::plan::pb::range_win::win_frame_rs,
    #[cfg(feature = "host-pg")]
    sift_agg_win_rolling_frame: crate::agg::plan::pb::exports::join::sift_agg_win_rolling_frame,
    #[cfg(feature = "host-pg")]
    sift_agg_window_alloc: crate::agg::plan::pb::exports::join::sift_agg_window_alloc,
    #[cfg(feature = "host-pg")]
    sift_agg_window_datum: crate::agg::plan::pb::exports::join::sift_agg_window_datum,
    #[cfg(feature = "host-pg")]
    sift_agg_window_step: crate::agg::plan::pb::exports::join::sift_agg_window_step,
    #[cfg(feature = "host-pg")]
    sift_datebin_raise: crate::agg::plan::pb::exports::join::sift_datebin_raise,
    #[cfg(feature = "host-pg")]
    sift_numavg_datum: crate::agg::plan::pb::exports::join::sift_numavg_datum,
    #[cfg(feature = "host-pg")]
    sift_text_qual_holds: crate::agg::plan::pb::misc::sift_text_qual_holds,
    #[cfg(feature = "host-pg")]
    sift_agg_fetch_cost: crate::agg::plan::pb::read::sift_agg_fetch_cost,
    #[cfg(feature = "host-pg")]
    sift_agg_join_path_info: sift_pg_agg_plan::plan::join::search::exports::sift_agg_join_path_info,
    #[cfg(feature = "host-pg")]
    sift_agg_scope_route_same: |a, b| unsafe {
        sift_pg_agg_plan::plan::scope::route_plan::sift_agg_scope_route_same(a.cast(), b.cast())
    },
    #[cfg(feature = "host-pg")]
    sift_agg_two_ext_plan_f2: |outer, inputs, inner, sub, inner_tl, id, unused, vqual, month, keys, quals, out| unsafe {
        sift_pg_agg_plan::plan::unnest::cells::two_map::sift_agg_two_ext_plan_f2(
            outer,
            inputs,
            inner,
            sub,
            inner_tl,
            id,
            unused,
            vqual,
            month,
            keys,
            quals,
            out.cast::<sift_pg_agg_plan::plan::abi::unnest::CSiftTwoExtPlan>().as_mut(),
        )
    },
    #[cfg(feature = "host-pg")]
    sift_two_unused_left_dim: sift_pg_agg_plan::plan::unnest::cells::two_dead::sift_two_unused_left_dim,
    #[cfg(feature = "host-pg")]
    sift_two_bind_dead_lookup_plan: |dim, ps, fact, lookup_ptr, cx| unsafe {
        sift_pg_agg_plan::plan::unnest::cells::two_bind::sift_two_bind_dead_lookup_plan(
            dim,
            ps,
            fact,
            lookup_ptr.cast::<sift_pg_agg_plan::plan::abi::unnest::CSiftTwoDeadLookup>().as_mut(),
            cx,
        )
    },
    #[cfg(feature = "host-pg")]
    sift_agg_agg_kind: sift_pg_agg_plan::plan::pb::exports::sift_agg_agg_kind,
    #[cfg(feature = "host-pg")]
    sift_agg_case_when: sift_pg_agg_plan::plan::bridge::ast_helpers::sift_agg_case_when,
};
