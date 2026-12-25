//! Core root runtime FFI cutover (`src/core/*.c` -> Rust).
//!
//! All fallible PostgreSQL host calls go through `SIFT_HOST_TRY`/`SIFT_HOST_CATCH`
//! C host hooks returning `SiftStatus` so `siglongjmp` never unwinds through Rust frames.

use core::ffi::{c_char, c_void};
pub use sift_abi::pg::BLCKSZ;
pub use sift_abi::pg::INVALID_BLOCK_NUMBER;
pub use sift_abi::pg::INVALID_OID;
use sift_abi::{
    SIFT_RS_ERR_DETAIL_CAP, SIFT_RS_ERR_HINT_CAP, SIFT_RS_ERR_MSG_CAP, SiftErrBuf, SiftStatus,
};

/// Returns a non-`Ok` `SiftStatus` from the enclosing function.
macro_rules! st_try {
    ($call:expr) => {
        match $call {
            sift_abi::SiftStatus::Ok => {}
            st => return st,
        }
    };
}
pub(crate) use st_try;

pub(crate) use crate::r3_f2_pc_ffi::pg_rs_call;

mod agg_heavy_ffi;
pub mod bounds_eval_ffi;
pub mod cachebudget;
pub mod cachebudget_evict;
pub mod cachebudget_ops;
pub mod col_names_orch_ffi;
#[cfg(feature = "testing")]
pub mod core_test;
pub mod core_entry_pg_ops;
pub mod core_entry_pg_ops_ext;
pub mod core_vis_dsm_ops;
pub mod crt;
pub mod dispatch;
pub mod errctx_extlock;
pub mod explain_json;
pub mod expr_eval_ffi;
pub mod expr_num_ffi;
pub mod expr_plan_ffi;
pub mod gen_sort_ffi;
pub mod horizon;
pub mod host_cb;
pub mod manifest_combiner;
pub mod memcensus_limits;
pub mod memtrack;
pub mod memtrack_telemetry_ffi;
pub mod meta_peek;
pub mod misc;
pub mod morsel_test_ffi;
pub mod ops_inspect;
pub mod osa_order_ffi;
pub mod parbuild;
pub mod part_lock;
pub mod progress;
pub mod progress_ops;
pub mod progress_sql;
pub mod qual_contains_ffi;
pub mod qual_pipeline_ffi;
pub mod reader;
pub mod reads;
pub mod shred_host_ops;
pub mod small_pg;
pub mod sortruns;
pub mod spec_pack_ffi;
pub mod src_fold_ffi;
pub mod test_harnesses_ffi;
pub mod verify;
pub mod vexpr_ext_ffi;
pub mod worker;
pub mod writer;
pub mod xid_cache;

pub use sift_abi::ffi::CRelFileLocator;
/// PostgreSQL `LockRelId` (`storage/lock.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CLockRelId {
    pub rel_id: u32,
    pub db_id: u32,
}

/// PostgreSQL `FullTransactionId` (`access/transam.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CFullTransactionId {
    pub value: u64,
}

pub const INVALID_TXID: u32 = 0;
pub const FIRST_NORMAL_TXID: u32 = 3;
pub const MAX_BLOCK_NUMBER: u32 = 0xFFFF_FFFE;
#[inline]
pub const fn txid_is_normal(xid: u32) -> bool {
    xid >= FIRST_NORMAL_TXID
}

#[inline]
pub const fn txid_precedes(id1: u32, id2: u32) -> bool {
    (id1.wrapping_sub(id2) as i32) < 0
}

#[inline]
pub const fn fxid_is_valid(fxid: u64) -> bool {
    fxid != 0
}

#[inline]
pub const fn sift_fold64(a: u64, b: u64) -> u64 {
    a.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(b)
}

#[inline]
pub const fn sift_fmix64(mut x: u64) -> u64 {
    x ^= x >> 33;
    x = x.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    x ^= x >> 33;
    x = x.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
    x ^ (x >> 33)
}

/// Copies a Rust UTF-8 string into a fixed-capacity C NUL-terminated `c_char` buffer.
pub fn copy_cstr(dst: &mut [c_char], src: &str) -> u32 {
    if dst.is_empty() {
        return 0;
    }
    let bytes = src.as_bytes();
    let max_copy = dst.len() - 1;
    let mut n = bytes.len().min(max_copy);
    while n > 0 && (bytes[n - 1] == 0) {
        n -= 1;
    }
    for (i, &b) in bytes[..n].iter().enumerate() {
        dst[i] = b as c_char;
    }
    dst[n] = 0;
    n as u32
}

/// Copies a Rust UTF-8 string into a fixed-capacity NUL-terminated `u8` buffer.
pub fn copy_cstr_u8(dst: &mut [u8], src: &str) -> u32 {
    if dst.is_empty() {
        return 0;
    }
    let bytes = src.as_bytes();
    let max_copy = dst.len() - 1;
    let mut n = bytes.len().min(max_copy);
    while n > 0 && (bytes[n - 1] == 0) {
        n -= 1;
    }
    dst[..n].copy_from_slice(&bytes[..n]);
    dst[n] = 0;
    n as u32
}

/// Populates a `SiftErrBuf` with status, message, optional detail, and optional hint.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn set_err(
    err: *mut SiftErrBuf,
    st: SiftStatus,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
) -> SiftStatus {
    // SAFETY: caller passes a valid writable `SiftErrBuf` or null.
    if let Some(eb) = unsafe { err.as_mut() } {
        eb.status = st as u32;
        eb.arg0 = 0;
        eb.arg1 = 0;
        eb.msg_len = copy_cstr_u8(&mut eb.msg[..SIFT_RS_ERR_MSG_CAP], msg);
        eb.detail_len = match detail {
            Some(d) => copy_cstr_u8(&mut eb.detail[..SIFT_RS_ERR_DETAIL_CAP], d),
            None => {
                eb.detail[0] = 0;
                0
            }
        };
        eb.hint_len = match hint {
            Some(h) => copy_cstr_u8(&mut eb.hint[..SIFT_RS_ERR_HINT_CAP], h),
            None => {
                eb.hint[0] = 0;
                0
            }
        };
    }
    st
}

/// Reads a C string pointer into a `&str` lossily-free (returns `""` on null or invalid UTF-8).
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn cstr_or_empty<'a>(ptr: *const c_char) -> &'a str {
    if ptr.is_null() {
        return "";
    }
    // SAFETY: caller guarantees `ptr` is NUL-terminated.
    unsafe { core::ffi::CStr::from_ptr(ptr) }
        .to_str()
        .unwrap_or("")
}

/// Phase visit IDs forwarded to C `sift_phase_visit(...)` under `SIFT_TESTING`.
#[repr(i32)]
#[derive(Clone, Copy, Debug)]
pub enum R3PhaseVisit {
    ReleaseGrant = 0,
    CacheTrackingSlot = 1,
    CacheReleaseContainerSlot = 2,
    CacheMarkChildren = 3,
    CacheResolvePendingResets = 4,
    CacheRegisterContainer = 5,
    CacheContainerLookup = 6,
    CacheContainerReserve = 7,
    CacheFindAnyTrackedEntry = 8,
    ProgressClaim = 9,
    ProgressSnapshot = 10,
    ProgressVisit = 11,
    ProgressPublish = 12,
    ProgressExit = 13,
    ProgressSubxact = 14,
    ProgressTransition = 15,
    ProgressBuildUnit = 16,
    ProgressEnter = 17,
    ProgressRecordValue = 18,
    ProgressFinish = 19,
    ProgressSqlLimitDefaults = 20,
    ProgressSqlResourceBounds = 21,
    ProgressSqlSampleRows = 22,
    ProgressSqlSum = 23,
    ProgressSqlReportRow = 24,
    ProgressSqlResourceUsage = 25,
    ProgressSqlExplain = 26,
    ProgressSqlRows = 27,
    OpsObjectAccess = 28,
}

pub(crate) use crt::cache_prog::sift_r3_host_phase_visit;
pub(crate) use crt::runtime::sift_r3_host_xact_touch;

unsafe extern "C" {
    pub fn sift_r3_host_now_us() -> i64;
    pub fn sift_r3_host_check_interrupts(err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_r3_host_rel_name(rel: *mut c_void) -> *const c_char;
    pub fn sift_r3_host_rel_oid(rel: *mut c_void) -> u32;
}
