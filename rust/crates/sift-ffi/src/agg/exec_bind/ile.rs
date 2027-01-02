use sift_pg_agg_exec::host::IleHooks;
pub const ILE: IleHooks = IleHooks {
    #[cfg(feature = "host-pg")]
    sift_agg_spec_pack: sift_pg_agg_plan::ile::host_spec::sift_agg_spec_pack,
    #[cfg(feature = "host-pg")]
    sift_agg_spec_unpack: sift_pg_agg_plan::ile::host_spec::sift_agg_spec_unpack,
    #[cfg(feature = "host-pg")]
    sift_agg_xdim_key_col: sift_pg_agg_plan::ile::host_spec::sift_agg_xdim_key_col,
    #[cfg(feature = "host-pg")]
    sift_agg_base_rel_ok: sift_pg_agg_plan::ile::keys_src::sift_agg_base_rel_ok,
    #[cfg(feature = "host-pg")]
    sift_agg_rel_sources_alloc: sift_pg_agg_plan::ile::keys_src::rel_sources,
    #[cfg(feature = "host-pg")]
    sift_agg_rescan_child: sift_pg_agg_plan::ile::keys_src::sift_agg_rescan_child,
    #[cfg(feature = "host-pg")]
    sift_agg_source_close: sift_pg_agg_plan::ile::keys_src::sift_agg_source_close,
    #[cfg(feature = "host-pg")]
    sift_agg_source_enter: sift_pg_agg_plan::ile::keys_src::sift_agg_source_enter,
    #[cfg(feature = "host-pg")]
    sift_agg_source_open: sift_pg_agg_plan::ile::keys_src::sift_agg_source_open,
    #[cfg(feature = "host-pg")]
    sift_agg_source_scan_price: sift_pg_agg_plan::ile::keys_src::sift_agg_source_scan_price,
    #[cfg(feature = "host-pg")]
    sift_agg_source_usable: sift_pg_agg_plan::ile::keys_src::source_usable,
    #[cfg(feature = "host-pg")]
    sift_agg_table_lead: sift_pg_agg_plan::ile::keys_src::sift_agg_table_lead,
    #[cfg(feature = "host-pg")]
    sift_agg_text_chunk: sift_pg_agg_plan::ile::periodic_text::sift_agg_text_chunk,
    #[cfg(feature = "host-pg")]
    sift_agg_text_close: |state| unsafe {
        if !state.is_null() {
            sift_pg_base::pg::frame::global::result_out((), |_| {
                sift_pg_agg_plan::ile::periodic_text::sift_agg_text_close(sift_pg_base::pg::PgOwned::from_opaque(
                    state,
                )?)
            })
        }
    },
    #[cfg(feature = "host-pg")]
    sift_agg_text_open: |spec, heap, snap, parent| unsafe {
        use sift_pg_base::pg::{McxtOps, McxtRef, planner};
        sift_pg_base::pg::frame::global::result_out(core::ptr::null_mut(), |out| {
            *out = sift_pg_agg_plan::ile::periodic_text::sift_agg_text_open(
                &*spec,
                planner::live(heap)?,
                planner::live(snap)?,
                McxtRef::from_raw(parent),
            )?
            .as_opaque();
            Ok(())
        })
    },
    #[cfg(feature = "host-pg")]
    agg_planned_qual_may_raise: sift_pg_agg_plan::ile::safety::agg_planned_qual_may_raise,
    #[cfg(feature = "host-pg")]
    agg_planned_rinfos_may_raise: sift_pg_agg_plan::ile::safety::agg_planned_rinfos_may_raise,
    #[cfg(feature = "host-pg")]
    agg_query_has_rls: sift_pg_agg_plan::ile::safety::agg_query_has_rls,
    #[cfg(feature = "host-pg")]
    agg_index_col: sift_pg_agg_plan::ile::safety::agg_index_col,
    #[cfg(feature = "host-pg")]
    agg_node_alone: sift_pg_agg_plan::ile::safety::agg_node_alone,
    #[cfg(feature = "host-pg")]
    agg_node_has_exec_param: sift_pg_agg_plan::ile::safety::agg_node_has_exec_param,
    #[cfg(feature = "host-pg")]
    agg_node_has_param: sift_pg_agg_plan::ile::safety::agg_node_has_param,
    #[cfg(feature = "host-pg")]
    agg_node_may_raise: sift_pg_agg_plan::ile::safety::agg_node_may_raise,
    #[cfg(feature = "host-pg")]
    agg_node_quiet: sift_pg_agg_plan::ile::safety::agg_node_quiet,
    #[cfg(feature = "host-pg")]
    agg_planned_expr_may_raise: sift_pg_agg_plan::ile::safety::agg_planned_expr_may_raise,
    #[cfg(feature = "host-pg")]
    sift_agg_var_nonnull: |root, rel, var| unsafe {
        use sift_pg_base::pg::{borrow::PgRef, planner};
        let Some(var) = PgRef::from_raw(var) else { return false };
        sift_pg_base::pg::frame::global::result_out(false, |out| {
            *out = sift_pg_agg_plan::ile::unique_key::sift_agg_var_nonnull(
                planner::live(root)?,
                PgRef::from_raw(rel.cast()),
                var,
            )?;
            Ok(())
        })
    },
    #[cfg(feature = "host-pg")]
    sift_agg_force_price: sift_pg_agg_plan::ile::util::sift_agg_force_price,
    #[cfg(feature = "host-pg")]
    sift_agg_input_holds: sift_pg_agg_plan::ile::util::sift_agg_input_holds,
    #[cfg(feature = "host-pg")]
    sift_agg_rel_card_view: sift_pg_agg_plan::ile::util::sift_agg_rel_card_view,
    #[cfg(feature = "host-pg")]
    sift_agg_rel_open: sift_pg_agg_plan::ile::util::sift_agg_rel_open,
    #[cfg(feature = "host-pg")]
    sift_agg_rel_ordered: sift_pg_agg_plan::ile::util::sift_agg_rel_ordered,
    #[cfg(feature = "host-pg")]
    sift_agg_rel_owned: sift_pg_agg_plan::ile::util::sift_agg_rel_owned,
    #[cfg(feature = "host-pg")]
    sift_agg_rel_sorted_by: sift_pg_agg_plan::ile::util::sift_agg_rel_sorted_by,
    #[cfg(feature = "host-pg")]
    sift_agg_quals_in_order: sift_pg_agg_plan::plan::unnest::plan::sift_agg_quals_in_order,
};
