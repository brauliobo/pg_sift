//! Calls from the table code into the engine layer.

#[cfg(feature = "host-pg")]
use core::ffi::c_char;
use core::ffi::c_void;
#[cfg(feature = "host-pg")]
use sift_abi::ffi::CItemPointerData;

use super::host;

host_table! {
engine EngineHost;
#[cfg(feature = "host-pg")]
#[allow(non_snake_case)]
rs_unsafe fn IsolationUsesXactSnapshot() -> bool;
#[cfg(feature = "host-pg")]
rs_safe fn direct_stor_op(
    op: u32,
    a: &mut crate::f2::leaf::SiftTblLeafArgs,
) -> Option<Result<(), sift_host::SiftError>>;
#[cfg(feature = "host-pg")]
rs_safe fn emit_pg_msg(
    elevel: i64,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
) -> Result<(), sift_host::SiftError>;
#[cfg(feature = "host-pg")]
rs_safe fn jpg_in(
    op: u32,
    a: u64,
    b: u64,
    c: u64,
    inp: &[u64],
) -> Result<u64, sift_host::SiftError>;
#[cfg(feature = "host-pg")]
rs_safe fn key_order_check_rs(
    rel: *mut c_void,
    spec: *const c_char,
) -> Result<*mut c_char, sift_host::SiftError>;
#[cfg(feature = "host-pg")]
rs_safe fn key_order_notice_rs(
    rel: *mut c_void,
    spec: *const c_char,
) -> Result<(), sift_host::SiftError>;
#[cfg(feature = "host-pg")]
rs_safe fn mcxt_delete(cx: *mut c_void) -> Result<(), sift_host::SiftError>;
#[cfg(feature = "host-pg")]
rs_safe fn pg_drop_owned_slot(slot: *mut c_void) -> Result<(), sift_host::SiftError>;
#[cfg(feature = "host-pg")]
rs_unsafe fn ptr_at(base: *mut c_void, off: usize) -> *mut c_void;
#[cfg(feature = "host-pg")]
rs_unsafe fn quar_host_view(
    q_raw: *mut c_void,
    view_out: *mut sift_pg_core::sys::runtime::quarantine::CQuarShmView,
);
rs_unsafe fn sift_col_delta_fold_apply_group(
    rb: *mut c_void,
    p: *const sift_pg_base::abi::sift_types::CSiftColDeltaPatch,
);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_col_wbuf_lookup_ok(
    def: *const sift_pg_base::abi::sift_types::SiftColDef,
    p: *const c_void,
) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_conn_parse(
    text: *const c_char,
    err: *mut *const c_char,
) -> *mut c_void;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_conn_specs_free(all: *mut c_void);
#[cfg(feature = "host-pg")]
c_safe fn sift_maint_standby_streams() -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_quar_table() -> *mut c_void;
#[cfg(feature = "host-pg")]
rs_safe fn slot_tid() -> usize;
#[cfg(feature = "host-pg")]
rs_unsafe fn tupdesc_attr(d: *const c_void, idx: usize) -> *mut u8;
}

#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_key_from_tid(tid: *const CItemPointerData) -> u64 {
    unsafe { (*tid).to_u64() }
}

#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_key_to_tid(key: u64, tid: *mut CItemPointerData) {
    unsafe { tid.write(CItemPointerData::from_u64(key)) }
}
