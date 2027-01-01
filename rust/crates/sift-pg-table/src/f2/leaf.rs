pub use crate::host::{
    sift_am_oid_is_derived, sift_cache_discard_all, sift_index_retirement_begin, sift_maint_here_available,
};
use core::ffi::{c_int, c_void};
pub use sift_pg_base::pg::externs::{
    GetTopTransactionIdIfAny, TransactionIdDidCommit, TransactionIdIsCurrentTransactionId, TransactionIdIsInProgress,
    pfree,
};
unsafe extern "C" {
    fn sift_tbl_leaf_q(op: u32, p0: *const c_void, p1: *const c_void, i0: i64) -> u64;
    pub fn heap_freetuple(htup: *mut sift_pg_base::sys::pg::HeapTupleData);
}
pub use sift_pg_base::pg::externs::list_free;
pub use sift_pg_base::pg::externs::sift_tbl_is_table;
#[inline]
pub fn sift_db_has_extension() -> bool {
    crate::f2::pg::has_extension().map(|value| value as u64).unwrap_or(0) != 0
}
pub(crate) fn utility_tag(node: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>) -> u64 {
    unsafe {
        sift_tbl_leaf_q(sift_table_f2::f2_leaf_wire_types::Q_UTIL_NODE_TAG, node.as_ptr().cast(), core::ptr::null(), 0)
    }
}
pub(crate) fn reindex_callback(register: bool) {
    unsafe {
        sift_tbl_leaf_q(
            sift_table_f2::f2_leaf_wire_types::Q_UTIL_REINDEX_CB,
            core::ptr::null(),
            core::ptr::null(),
            i64::from(register),
        )
    };
}
#[inline]
pub fn xid_status_flags(xn: u32, xm: u32) -> u64 {
    let mut fl = 0u64;
    unsafe {
        if xn >= 3 {
            if TransactionIdIsCurrentTransactionId(xn) {
                fl |= 1;
            } else if TransactionIdIsInProgress(xn) {
                fl |= 2;
            } else if TransactionIdDidCommit(xn) {
                fl |= 4;
            }
        }
        if xm != 0 {
            if TransactionIdIsCurrentTransactionId(xm) {
                fl |= 8;
            } else if TransactionIdIsInProgress(xm) {
                fl |= 16;
            }
        }
    }
    fl
}
/// F1 option descriptor metadata `(kind, unit_kind, min, max)` mirrored from `SiftTblOpt`.
pub const F1_OPT_META: [(c_int, usize, c_int, u32); 17] = [
    (1, 1, 2048, 8192),   // write_buffer_limit (KB)
    (0, 0, 0, 0),         // wide_rows
    (0, 0, 0, 0),         // inline_promote
    (0, 0, 0, 0),         // async_promote
    (1, 0, 0, 99),        // backpressure
    (0, 0, 0, 0),         // hot_update
    (0, 0, 0, 0),         // bulk_groups
    (0, 0, 0, 0),         // dict_lookup
    (0, 0, 0, 0),         // key_table
    (2, 0, 0, 0),         // compression
    (1, 0, 1, 100),       // dead_rewrite_pct
    (0, 0, 0, 0),         // auto_defrag
    (1, 0, 1, 100),       // auto_defrag_free_pct
    (1, 2, 0, 1_048_576), // auto_defrag_budget (MB)
    (0, 0, 0, 0),         // auto_defrag_coalesce
    (0, 0, 0, 0),         // auto_defrag_indexes
    (2, 0, 0, 0),         // key_order
];
