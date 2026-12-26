use sift_pg_table::host::EngineHost;

pub(super) static TABLE: EngineHost = EngineHost {
    #[cfg(feature = "host-pg")]
    #[allow(non_snake_case)]
    IsolationUsesXactSnapshot: crate::f1::dml::c_prims::IsolationUsesXactSnapshot,
    #[cfg(feature = "host-pg")]
    direct_stor_op: crate::f1::dml::stor_direct::direct_stor_op,
    #[cfg(feature = "host-pg")]
    emit_pg_msg: crate::f1::dml::c_prims::emit_pg_msg,
    #[cfg(feature = "host-pg")]
    jpg_in: crate::agg::plan::join::pg_leaf::jpg_in,
    #[cfg(feature = "host-pg")]
    key_order_check_rs: crate::f1::dml::aux_bulk::key_order_check_rs,
    #[cfg(feature = "host-pg")]
    key_order_notice_rs: crate::f1::dml::aux_bulk::key_order_notice_rs,
    #[cfg(feature = "host-pg")]
    mcxt_delete: crate::f1::dml::c_prims::mcxt_delete,
    #[cfg(feature = "host-pg")]
    pg_drop_owned_slot: crate::agg::plan::join::pg_leaf::pg_drop_owned_slot,
    #[cfg(feature = "host-pg")]
    ptr_at: crate::f1::dml::c_prims::ptr_at,
    #[cfg(feature = "host-pg")]
    quar_host_view: crate::agg::plan::quarantine::pg_entry::quar_host_view,
    sift_col_delta_fold_apply_group: |rb, p| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe { crate::f2::col_delta_fold_group::sift_col_delta_fold_apply_group(rb.cast(), p) }
    },
    #[cfg(feature = "host-pg")]
    sift_col_wbuf_lookup_ok: |def, p| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe { crate::f1::scan::point_scope::sift_col_wbuf_lookup_ok(def, p.cast()) }
    },
    #[cfg(feature = "host-pg")]
    sift_conn_parse: |text, err| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe { crate::f1::conn::decl::sift_conn_parse(text, err).cast() }
    },
    #[cfg(feature = "host-pg")]
    sift_conn_specs_free: |all| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe { crate::f1::conn::decl::sift_conn_specs_free(all.cast()) }
    },
    #[cfg(feature = "host-pg")]
    sift_key_from_tid: crate::f1::dml::c_prims::sift_key_from_tid,
    #[cfg(feature = "host-pg")]
    sift_key_to_tid: crate::f1::dml::c_prims::sift_key_to_tid,
    #[cfg(feature = "host-pg")]
    sift_maint_standby_streams: crate::f1::store::space_ops::sift_maint_standby_streams,
    #[cfg(feature = "host-pg")]
    sift_quar_table: crate::agg::plan::quarantine::pg_entry::sift_quar_table,
    #[cfg(feature = "host-pg")]
    slot_tid: crate::f1::dml::c_prims::scan_off::slot_tid,
    #[cfg(feature = "host-pg")]
    tupdesc_attr: crate::f1::dml::c_prims::tupdesc_attr,
};
