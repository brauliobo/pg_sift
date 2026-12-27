pub use crate::host::sift_am_oid_is_derived;
pub use crate::host::sift_cache_discard_all;
pub use crate::host::sift_index_retirement_begin;
pub use crate::host::sift_maint_here_available;
use core::ffi::{c_char, c_int, c_void};

pub use sift_pg_base::pg::externs::{
    GetTopTransactionIdIfAny, TransactionIdDidAbort, TransactionIdDidCommit,
    TransactionIdIsCurrentTransactionId, TransactionIdIsInProgress, pfree,
};

unsafe extern "C" {
    pub fn sift_tbl_leaf_q(op: u32, p0: *const c_void, p1: *const c_void, i0: i64) -> u64;
    pub fn heap_freetuple(htup: *mut c_void);
}
#[allow(unused_imports)]
pub use sift_pg_base::pg::externs::list_free;
#[allow(unused_imports)]
pub use sift_pg_base::pg::externs::sift_tbl_is_table;

#[inline]
pub fn sift_db_has_extension() -> bool {
    crate::f2::pg::has_extension()
        .map(|value| value as u64)
        .unwrap_or(0)
        != 0
}

#[inline]
pub fn tbl_q(op: u32, p0: *const c_void, p1: *const c_void, i0: i64) -> u64 {
    if let Some(v) = crate::f2::leaf_fast::fast_q(op, p0, p1, i0) {
        return v;
    }
    // SAFETY: `sift_tbl_leaf_q` executes non-throwing PG field reads and queries.
    unsafe { sift_tbl_leaf_q(op, p0, p1, i0) }
}

#[inline]
pub fn tbl_q_bool(op: u32, p0: *const c_void, p1: *const c_void, i0: i64) -> bool {
    tbl_q(op, p0, p1, i0) != 0
}

#[inline]
pub fn tbl_q_ptr(op: u32, p0: *const sift_abi::PgList, p1: *const c_void, i0: i64) -> *mut c_void {
    tbl_q(op, p0.cast(), p1, i0) as usize as *mut c_void
}

#[inline]
pub fn tbl_q_cstr(op: u32, p0: *const c_void, p1: *const c_void, i0: i64) -> *const c_char {
    tbl_q(op, p0, p1, i0) as usize as *const c_char
}

#[inline]
pub fn xid_status_flags(xn: u32, xm: u32) -> u64 {
    let mut fl = 0u64;
    // SAFETY: PG XID state checks are non-throwing C functions.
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

/* ---- Common non-throwing query codes (1..199) ---- */

pub const Q_REL_NAME: u32 = 1;
pub const Q_REL_NS: u32 = 2;
pub const Q_REL_OID: u32 = 3;
pub const Q_WAL_NEWLEN: u32 = 4;
pub const Q_WAL_OLDLEN: u32 = 5;
pub const Q_OPT_F2_GUCS: u32 = 12;
pub const Q_OPT_F1_STR_GUC: u32 = 13;
pub const Q_OPT_IS_BIN_UPGRADE: u32 = 14;
pub const Q_ROW_TMFD_APPLY: u32 = 16;
pub const Q_ROW_SCAN_REL: u32 = 17;
pub const Q_ROW_SCAN_SNAP: u32 = 18;
pub const Q_UTIL_REINDEX_CB: u32 = 24;
pub const Q_UTIL_VAL_NOTE: u32 = 26;
pub const Q_UTIL_GET_VAC_WK: u32 = 27;
pub const Q_UTIL_SET_VAC_WK: u32 = 28;
pub const Q_UTIL_ALTER_SET_CMDS: u32 = 29;
pub const Q_UTIL_LIST_LEN: u32 = 30;
pub const Q_UTIL_LIST_NTH_OID: u32 = 31;
pub const Q_UTIL_LIST_NTH_PTR: u32 = 32;
pub const Q_UTIL_NODE_TAG: u32 = 34;
