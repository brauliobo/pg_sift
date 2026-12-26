//! ile targets of the aggregate executor's host table.

use sift_pg_agg_exec::host::IleHooks;

pub const ILE: IleHooks = IleHooks {
    #[cfg(feature = "host-pg")]
    sift_agg_spec_pack: crate::ile::host_spec::sift_agg_spec_pack,
    #[cfg(feature = "host-pg")]
    sift_agg_spec_unpack: crate::ile::host_spec::sift_agg_spec_unpack,
    #[cfg(feature = "host-pg")]
    sift_agg_xdim_key_col: crate::ile::host_spec::sift_agg_xdim_key_col,
    #[cfg(feature = "host-pg")]
    sift_agg_base_rel_ok: crate::ile::keys_src::sift_agg_base_rel_ok,
    #[cfg(feature = "host-pg")]
    sift_agg_rel_sources_alloc: crate::ile::keys_src::sift_agg_rel_sources_alloc,
    #[cfg(feature = "host-pg")]
    sift_agg_rescan_child: crate::ile::keys_src::sift_agg_rescan_child,
    #[cfg(feature = "host-pg")]
    sift_agg_source_close: crate::ile::keys_src::sift_agg_source_close,
    #[cfg(feature = "host-pg")]
    sift_agg_source_enter: crate::ile::keys_src::sift_agg_source_enter,
    #[cfg(feature = "host-pg")]
    sift_agg_source_open: crate::ile::keys_src::sift_agg_source_open,
    #[cfg(feature = "host-pg")]
    sift_agg_source_scan_price: crate::ile::keys_src::sift_agg_source_scan_price,
    #[cfg(feature = "host-pg")]
    sift_agg_source_usable: crate::ile::keys_src::sift_agg_source_usable,
    #[cfg(feature = "host-pg")]
    sift_agg_table_lead: crate::ile::keys_src::sift_agg_table_lead,
    #[cfg(feature = "host-pg")]
    sift_agg_text_chunk: crate::ile::periodic_text::sift_agg_text_chunk,
    #[cfg(feature = "host-pg")]
    sift_agg_text_close: crate::ile::periodic_text::sift_agg_text_close,
    #[cfg(feature = "host-pg")]
    sift_agg_text_open: crate::ile::periodic_text::sift_agg_text_open,
    #[cfg(feature = "host-pg")]
    agg_planned_qual_may_raise: crate::ile::safety::agg_planned_qual_may_raise,
    #[cfg(feature = "host-pg")]
    agg_planned_rinfos_may_raise: crate::ile::safety::agg_planned_rinfos_may_raise,
    #[cfg(feature = "host-pg")]
    agg_query_has_rls: crate::ile::safety::agg_query_has_rls,
    #[cfg(feature = "host-pg")]
    agg_index_col: crate::ile::safety_pred::agg_index_col,
    #[cfg(feature = "host-pg")]
    agg_node_alone: crate::ile::safety_pred::agg_node_alone,
    #[cfg(feature = "host-pg")]
    agg_node_has_exec_param: crate::ile::safety_pred::agg_node_has_exec_param,
    #[cfg(feature = "host-pg")]
    agg_node_has_param: crate::ile::safety_pred::agg_node_has_param,
    #[cfg(feature = "host-pg")]
    agg_node_quiet: crate::ile::safety_pred::agg_node_quiet,
    #[cfg(feature = "host-pg")]
    agg_planned_expr_may_raise: crate::ile::safety_pred::agg_planned_expr_may_raise,
    #[cfg(feature = "host-pg")]
    sift_agg_var_nonnull: crate::ile::unique_key::sift_agg_var_nonnull,
    #[cfg(feature = "host-pg")]
    sift_agg_force_price: crate::ile::util::sift_agg_force_price,
    #[cfg(feature = "host-pg")]
    sift_agg_input_holds: crate::ile::util::sift_agg_input_holds,
    #[cfg(feature = "host-pg")]
    sift_agg_rel_card_view: crate::ile::util::sift_agg_rel_card_view,
    #[cfg(feature = "host-pg")]
    sift_agg_rel_open: crate::ile::util::sift_agg_rel_open,
    #[cfg(feature = "host-pg")]
    sift_agg_rel_ordered: crate::ile::util::sift_agg_rel_ordered,
    #[cfg(feature = "host-pg")]
    sift_agg_rel_owned: crate::ile::util::sift_agg_rel_owned,
    #[cfg(feature = "host-pg")]
    sift_agg_rel_sorted_by: crate::ile::util::sift_agg_rel_sorted_by,
};
