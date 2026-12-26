//! Unified PostgreSQL host leaf dispatcher (`SiftTblLeafArgs`, `sift_tbl_leaf_op`,
//! `sift_tbl_leaf_q`) shared across common Table AM/opts/row/utility and Format 1
//! table orchestration modules.
//!
//! Every fallible PostgreSQL C-API call runs inside `SIFT_HOST_TRY` / `SIFT_HOST_CATCH`
//! via `sift_tbl_leaf_op`, guaranteeing zero `siglongjmp` across Rust stack frames.

pub use crate::host::sift_am_oid_is_derived;
pub use crate::host::sift_cache_discard_all;
pub use crate::host::sift_index_retirement_begin;
pub use crate::host::sift_maint_here_available;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
pub use sift_pg_base::pg::externs::{
    GetTopTransactionIdIfAny, TransactionIdDidAbort, TransactionIdDidCommit,
    TransactionIdIsCurrentTransactionId, TransactionIdIsInProgress, pfree,
};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use sift_pg_base::guard::host_try;

/// Unified argument carrier for `sift_tbl_leaf_op` (`src/host_pg/table_f1_pg.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftTblLeafArgs {
    pub p: [*mut c_void; 8],
    pub u: [u64; 6],
    pub i: [i64; 4],
}

impl Default for SiftTblLeafArgs {
    fn default() -> Self {
        Self {
            p: [ptr::null_mut(); 8],
            u: [0; 6],
            i: [0; 4],
        }
    }
}

unsafe extern "C" {
    pub fn sift_tbl_leaf_op(op: u32, a: *mut SiftTblLeafArgs, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_tbl_leaf_q(op: u32, p0: *const c_void, p1: *const c_void, i0: i64) -> u64;
    pub fn heap_freetuple(htup: *mut c_void);
}
#[allow(unused_imports)]
pub use sift_pg_base::pg::externs::list_free;
#[allow(unused_imports)]
pub use sift_pg_base::pg::externs::sift_tbl_is_table;

#[inline]
pub unsafe fn sift_db_has_extension() -> bool {
    syscat(43, &[], &[], 0, 0).unwrap_or(0) != 0
}

#[inline]
pub fn tbl_op(op: u32, a: &mut SiftTblLeafArgs) -> Result<(), SiftError> {
    if let Some(res) = crate::f2::leaf_fast::fast_op(op, a) {
        return res;
    }
    host_try(|eb| {
        // SAFETY: `sift_tbl_leaf_op` wraps all PG calls inside `SIFT_HOST_TRY`.
        unsafe { sift_tbl_leaf_op(op, a, eb) }
    })
}

#[inline]
pub fn tbl_call(
    op: u32,
    p: &[*mut c_void],
    u: &[u64],
    i: &[i64],
) -> Result<SiftTblLeafArgs, SiftError> {
    let mut a = SiftTblLeafArgs::default();
    for (idx, &v) in p.iter().enumerate() {
        a.p[idx] = v;
    }
    for (idx, &v) in u.iter().enumerate() {
        a.u[idx] = v;
    }
    for (idx, &v) in i.iter().enumerate() {
        a.i[idx] = v;
    }
    tbl_op(op, &mut a)?;
    Ok(a)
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
pub fn tbl_q_ptr(op: u32, p0: *const c_void, p1: *const c_void, i0: i64) -> *mut c_void {
    tbl_q(op, p0, p1, i0) as usize as *mut c_void
}

#[inline]
pub fn tbl_q_cstr(op: u32, p0: *const c_void, p1: *const c_void, i0: i64) -> *const c_char {
    tbl_q(op, p0, p1, i0) as usize as *const c_char
}

#[inline]
pub fn syscat(sub: i64, p: &[*mut c_void], u: &[u64], i1: i64, i2: i64) -> Result<u64, SiftError> {
    Ok(tbl_call(OP_SYSCAT, p, u, &[sub, i1, i2])?.u[0])
}

#[inline]
pub fn syscat_ptr(
    sub: i64,
    p: &[*mut c_void],
    u: &[u64],
    i1: i64,
) -> Result<*mut c_void, SiftError> {
    Ok(syscat(sub, p, u, i1, 0)? as usize as *mut c_void)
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

/* ---- Common leaf op codes (1..199, handled in src/host_pg/table_f1_pg.c) ---- */

pub const OP_OWNER_SQL: u32 = 1;
pub const OP_SYSCAT: u32 = 4;
pub const OP_DERIVED: u32 = 5;
pub const OP_AST: u32 = 6;
pub const OP_OPS_CALL: u32 = 7;
pub const OP_CHECK_REQ: u32 = 8;
pub const OP_CFG_SCAN_BEGIN: u32 = 9;
pub const OP_CFG_SCAN_NEXT: u32 = 10;
pub const OP_CFG_SCAN_END: u32 = 11;
pub const OP_CAT_DELETE_TUP: u32 = 13;
pub const OP_CAT_INSERT_OPT: u32 = 14;
pub const OP_SLOT_TUP: u32 = 15;
pub const OP_TRG_READ: u32 = 18;
pub const OP_WAL_PUB_CHECK: u32 = 19;
pub const OP_WAL_ANY_SLOT_DECODES: u32 = 20;
pub const OP_WAL_INSERT: u32 = 21;
pub const OP_WAL_DECODE_ENQUEUE: u32 = 22;
pub const OP_WAL_DAMAGE: u32 = 23;
pub const OP_OPT_PARSE: u32 = 30;
pub const OP_OPT_NAMES_ARR: u32 = 31;
pub const OP_CSTR_TO_TEXT_DATUM: u32 = 32;
pub const OP_OPT_ATT_INFO: u32 = 33;
pub const OP_OPT_SRF: u32 = 36;
pub const OP_ROW_MISC: u32 = 57;
pub const OP_ROW_INDEX_DEL: u32 = 58;
pub const OP_UTIL_REINDEX_READY: u32 = 72;
pub const OP_UTIL_VAL_OP: u32 = 77;
pub const OP_UTIL_DROP_SESS: u32 = 81;
pub const OP_UTIL_EVTRIG_SPI: u32 = 82;
pub const OP_UTIL_CALL_NEXT: u32 = 83;
pub const OP_UTIL_CONSTRAINT_ATT: u32 = 84;

/* ---- Common non-throwing query codes (1..199) ---- */

pub const Q_REL_NAME: u32 = 1;
pub const Q_REL_NS: u32 = 2;
pub const Q_REL_OID: u32 = 3;
pub const Q_WAL_NEWLEN: u32 = 4;
pub const Q_WAL_OLDLEN: u32 = 5;
pub const Q_WAL_REC_INFO: u32 = 7;
pub const Q_WAL_BUF_REC_INFO: u32 = 8;
pub const Q_OPT_F2_GUCS: u32 = 12;
pub const Q_OPT_F1_STR_GUC: u32 = 13;
pub const Q_OPT_IS_BIN_UPGRADE: u32 = 14;
pub const Q_ROW_TMFD_APPLY: u32 = 16;
pub const Q_ROW_SCAN_REL: u32 = 17;
pub const Q_ROW_SCAN_SNAP: u32 = 18;
pub const Q_UTIL_REINDEX_CB: u32 = 24;
pub const Q_UTIL_VAL_KEY: u32 = 25;
pub const Q_UTIL_VAL_NOTE: u32 = 26;
pub const Q_UTIL_GET_VAC_WK: u32 = 27;
pub const Q_UTIL_SET_VAC_WK: u32 = 28;
pub const Q_UTIL_ALTER_SET_CMDS: u32 = 29;
pub const Q_UTIL_LIST_LEN: u32 = 30;
pub const Q_UTIL_LIST_NTH_OID: u32 = 31;
pub const Q_UTIL_LIST_NTH_PTR: u32 = 32;
pub const Q_UTIL_NODE_TAG: u32 = 34;
