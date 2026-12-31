use core::ffi::{c_char, c_void};
use sift_abi::ffi::CItemPointerData;
use sift_abi::handles::SiftConnSpecs;
use sift_pg_base::abi::sift_types;
use sift_pg_core::sys::runtime::quarantine;
host_table! {
engine EngineHost;
rs_unsafe fn isolation_uses_xact_snapshot() -> bool;
rs_safe fn direct_stor_op(rel: *mut sift_abi::HostRel) -> Result<u16, sift_host::SiftError>;
rs_safe fn emit_pg_msg(
    elevel: i64,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
) -> Result<(), sift_host::SiftError>;
rs_safe fn key_order_check_rs(
    rel: &sift_abi::HostRel,
    spec: &core::ffi::CStr,
) -> Result<*mut c_char, sift_host::SiftError>;
rs_safe fn key_order_notice_rs(
    rel: &sift_abi::HostRel,
    spec: &core::ffi::CStr,
) -> Result<(), sift_host::SiftError>;
rs_unsafe fn mcxt_delete(cx: *mut sift_abi::HostMemCtx) -> Result<(), sift_host::SiftError>;
rs_safe fn pg_drop_owned_slot(slot: *mut sift_abi::HostSlot) -> Result<(), sift_host::SiftError>;
rs_unsafe fn ptr_at(base: *const u8, off: usize) -> *mut c_void;
rs_unsafe fn quar_host_view(
    q_raw: *mut sift_abi::PgNode,
    view_out: *mut quarantine::CQuarShmView,
);
rs_unsafe fn sift_col_wbuf_lookup_ok(
    def: *const sift_types::SiftColDef,
    p: *const c_void,
) -> bool;
rs_unsafe fn sift_conn_parse(text: *const c_char, err: *mut *const c_char) -> *mut c_void;
rs_unsafe fn sift_conn_specs_free(all: *mut SiftConnSpecs);
c_safe fn sift_maint_standby_streams() -> bool;
c_unsafe fn sift_quar_table() -> *mut c_void;
rs_safe fn slot_tid() -> usize;
rs_unsafe fn tupdesc_attr(d: *const c_void, idx: usize) -> *mut u8;
}
pub(crate) unsafe fn sift_key_from_tid(tid: *const CItemPointerData) -> u64 {
    unsafe { (*tid).to_u64() }
}
