use sift_pg_table::host::F2Host;

pub(super) static TABLE: F2Host = F2Host {
    #[cfg(feature = "host-pg")]
    #[allow(non_snake_case)]
    MemoryContextGetParent: crate::f2::agg::preagg::core::host::MemoryContextGetParent,
    #[cfg(feature = "host-pg")]
    sift_am_oid_is_derived: crate::f2::preagg::pdl_pg::derived_bind::sift_am_oid_is_derived,
    #[cfg(feature = "host-pg")]
    sift_derived_restore_bases: crate::f2::preagg::pdl_pg::derived_am::sift_derived_restore_bases,
    #[cfg(feature = "host-pg")]
    sift_f2_attr_lossless_str: crate::f2::agg::source::store_schema_ops::sift_f2_attr_lossless_str,
    #[cfg(feature = "host-pg")]
    sift_f2_pred_nleaves: crate::f2::agg::leaf::pg_leaf_ext::sift_f2_pred_nleaves,
    #[cfg(feature = "host-pg")]
    sift_f2_pred_refuse: crate::f2::agg::source::pred::eval::sift_f2_pred_refuse,
    #[cfg(feature = "host-pg")]
    sift_f2_pred_sets_new: crate::f2::agg::source::pred::set::sift_f2_pred_sets_new,
    #[cfg(feature = "host-pg")]
    sift_f2_store_par_stream: crate::f2::agg::leaf::trampolines::sift_f2_store_par_stream,
    #[cfg(feature = "host-pg")]
    sift_f2_undecided: crate::f2::agg::source::pred::eval::sift_f2_undecided,
    #[cfg(feature = "host-pg")]
    sift_f2s_kept: crate::f2::scope::store::cfg_maps::sift_f2s_kept,
    #[cfg(feature = "host-pg")]
    sift_f2s_lineage_has_consumers:
        crate::f2::scope::store::bridge_rt::sift_f2s_lineage_has_consumers,
    #[cfg(feature = "host-pg")]
    sift_f2s_pair_types: crate::f2::scope::store::scope_open_rt::sift_f2s_pair_types,
    #[cfg(feature = "host-pg")]
    sift_preagg_decl_any: crate::f2::preagg::decl::sift_preagg_decl_any,
    #[cfg(feature = "host-pg")]
    sift_preagg_decl_parse: crate::f2::preagg::decl::sift_preagg_decl_parse,
    #[cfg(feature = "host-pg")]
    sift_r3_rs_num64_datum: crate::f2::agg::source::store_schema_ops::sift_r3_rs_num64_datum,
    #[cfg(feature = "host-pg")]
    sift_r3_rs_num64_exc_datum_inner:
        crate::f2::agg::proj::qual_store::sift_r3_rs_num64_exc_datum_inner,
    #[cfg(feature = "host-pg")]
    sift_r3_rs_store_hydrate_inner:
        crate::f2::agg::proj::qual_store::sift_r3_rs_store_hydrate_inner,
    #[cfg(feature = "host-pg")]
    sift_r3_rs_store_scopes_inner: crate::f2::agg::proj::qual_store::sift_r3_rs_store_scopes_inner,
};
