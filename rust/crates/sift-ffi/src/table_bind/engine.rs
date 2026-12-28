use crate::agg::plan::quarantine::pg_entry;
use crate::f1::conn::decl;
use crate::f1::dml::aux_bulk;
use crate::f1::dml::c_prims;
use crate::f1::dml::stor_direct;
use crate::f1::scan::point_scope;
use crate::f1::store::space_ops;
use sift_pg_table::host::EngineHost;
pub(super) static TABLE: EngineHost = EngineHost {
    #[cfg(feature = "host-pg")]
    isolation_uses_xact_snapshot: c_prims::isolation_uses_xact_snapshot,
    #[cfg(feature = "host-pg")]
    direct_stor_op: stor_direct::direct_stor_op,
    #[cfg(feature = "host-pg")]
    emit_pg_msg: c_prims::emit_pg_msg,
    #[cfg(feature = "host-pg")]
    key_order_check_rs: aux_bulk::key_order_check_rs,
    #[cfg(feature = "host-pg")]
    key_order_notice_rs: aux_bulk::key_order_notice_rs,
    #[cfg(feature = "host-pg")]
    mcxt_delete: c_prims::mcxt_delete,
    #[cfg(feature = "host-pg")]
    pg_drop_owned_slot: crate::agg::plan::join::pg::pg_drop_owned_slot,
    #[cfg(feature = "host-pg")]
    ptr_at: |p, o| unsafe { c_prims::ptr_at(p.cast(), o) },
    #[cfg(feature = "host-pg")]
    quar_host_view: |a0, a1| unsafe { pg_entry::quar_host_view(a0.cast(), a1) },
    #[cfg(feature = "host-pg")]
    sift_col_wbuf_lookup_ok: |def, p| unsafe {
        point_scope::sift_col_wbuf_lookup_ok(def, p.cast())
    },
    #[cfg(feature = "host-pg")]
    sift_conn_parse: |text, err| unsafe { decl::sift_conn_parse(text, err).cast() },
    #[cfg(feature = "host-pg")]
    sift_conn_specs_free: |all| unsafe { decl::sift_conn_specs_free(all.cast()) },
    #[cfg(feature = "host-pg")]
    sift_maint_standby_streams: space_ops::sift_maint_standby_streams,
    #[cfg(feature = "host-pg")]
    sift_quar_table: pg_entry::sift_quar_table,
    #[cfg(feature = "host-pg")]
    slot_tid: c_prims::scan_off::slot_tid,
    #[cfg(feature = "host-pg")]
    tupdesc_attr: c_prims::tupdesc_attr,
};
