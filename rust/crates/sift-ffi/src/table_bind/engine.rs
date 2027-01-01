use crate::agg::plan::quarantine::pg_entry;
use crate::f1::conn::decl;
use crate::f1::dml::aux_bulk;
use crate::f1::dml::c_prims;
use crate::f1::dml::stor_direct;
use crate::f1::scan::point_scope;
use crate::f1::store::space_ops;
use sift_pg_table::host::EngineHost;
pub(super) static TABLE: EngineHost = EngineHost {
    isolation_uses_xact_snapshot: c_prims::isolation_uses_xact_snapshot,
    direct_stor_op: stor_direct::direct_stor_op,
    emit_pg_msg: c_prims::emit_pg_msg,
    key_order_check_rs: aux_bulk::key_order_check_rs,
    key_order_notice_rs: aux_bulk::key_order_notice_rs,
    mcxt_delete: c_prims::mcxt_delete,
    pg_drop_owned_slot: |slot| {
        crate::agg::plan::join::pg::pg_drop_owned_slot(unsafe {
            sift_pg_base::pg::borrow::PgRef::from_raw(slot.cast())
        })
    },
    quarantine_state: pg_entry::quarantine_state,
    sift_col_wbuf_lookup_ok: point_scope::sift_col_wbuf_lookup_ok,
    sift_conn_parse: |text| unsafe { decl::sift_conn_parse(text).map(|s| decl::sift_conn_specs_free(s)).err() },
    sift_conn_specs_free: |all| unsafe { decl::sift_conn_specs_free(all.cast()) },
    sift_maint_standby_streams: space_ops::sift_maint_standby_streams,
    slot_tid: c_prims::scan_off::slot_tid,
};
