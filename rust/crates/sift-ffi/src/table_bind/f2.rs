use sift_pg_table::host::F2Host;
pub(super) static TABLE: F2Host = F2Host {
    pg_mcxt_parent: crate::f2::agg::preagg::core::host::pg_mcxt_parent,
    sift_am_oid_is_derived: crate::f2::preagg::pdl::derived_bind::sift_am_oid_is_derived,
    sift_derived_restore_bases: crate::f2::preagg::pdl::derived_am::sift_derived_restore_bases,
    sift_f2_attr_lossless_str: crate::f2::agg::source::store_schema::sift_f2_attr_lossless_str,
    sift_f2_pred_nleaves: crate::f2::agg::leaf::pg_leaf_ext::sift_f2_pred_nleaves,
    sift_f2_pred_refuse: crate::f2::agg::source::pred::eval::sift_f2_pred_refuse,
    sift_f2_pred_sets_new: crate::f2::agg::source::pred::set::sift_f2_pred_sets_new,
    sift_f2_store_par_stream: crate::f2::agg::leaf::trampolines::sift_f2_store_par_stream,
    sift_f2_undecided: crate::f2::agg::source::pred::eval::sift_f2_undecided,
    sift_f2s_kept: crate::f2::scope::store::cfg::maps::sift_f2s_kept,
    sift_f2s_lineage_has_consumers: crate::f2::scope::store::bridge_rt::sift_f2s_lineage_has_consumers,
    sift_f2s_pair_types: crate::f2::scope::store::open::sift_f2s_pair_types,
    sift_preagg_decl_any: crate::f2::preagg::decl::sift_preagg_decl_any,
    sift_preagg_decl_parse: crate::f2::preagg::decl::sift_preagg_decl_parse,
    sift_r3_rs_num64_datum: |key, scale, out, err| unsafe {
        sift_pg_base::guard::result_to_status(
            err,
            crate::f2::agg::proj::qual_store::sift_r3_rs_num64_datum(key, scale).map(|val| {
                sift_pg_base::guard::write_opt(out, val);
            }),
        )
    },
    sift_r3_rs_num64_exc_datum_inner: |p, len, cx, out, eb| unsafe {
        sift_pg_base::guard::result_to_status(
            eb,
            crate::f2::agg::proj::qual_store::sift_r3_rs_num64_exc_datum_inner(p, len, cx).map(|val| {
                sift_pg_base::guard::write_opt(out, val);
            }),
        )
    },
    sift_r3_rs_store_hydrate_inner: |rel, st, eb| unsafe {
        sift_pg_base::guard::result_to_status(
            eb,
            crate::f2::agg::proj::qual_store::sift_r3_rs_store_hydrate_inner(rel, st),
        )
    },
    sift_r3_rs_store_scopes_inner: |rel, st, eb| unsafe {
        sift_pg_base::guard::result_to_status(
            eb,
            crate::f2::agg::proj::qual_store::sift_r3_rs_store_scopes_inner(rel, st),
        )
    },
};
