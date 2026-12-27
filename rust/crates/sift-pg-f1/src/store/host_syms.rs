//! Direct Rust forwarders replacing former `extern "C"` self-FFI declarations in `f1::store::host`.

use core::ffi::c_void;

pub(crate) use crate::bm25::pg_b::exports_plan::sift_maintenance_busy;
pub(crate) use crate::host::sift_maint_standby_info;
pub(crate) use crate::host::sift_maint_unlock;
pub(crate) use crate::host::sift_wt_abort;
pub(crate) use crate::pg::externs::{
    GetCurrentCommandId, GetTopFullTransactionIdIfAny, GetTopTransactionIdIfAny, IsInParallelMode,
    MemoryContextDelete, MemoryContextReset, TransactionIdIsCurrentTransactionId, UnlockPage,
    sift_pg_lock_buffer as LockBuffer,
};
pub use crate::pg::externs::{
    GetCurrentTimestamp, RecoveryInProgress, ReleaseBuffer, UnlockReleaseBuffer, bms_free,
    hash_destroy,
};

#[inline]
pub unsafe fn xid_in_mvcc_snapshot(xid: u32, snapshot: *const sift_abi::HostSnap) -> bool {
    // SAFETY: forwarded to PG `XidInMVCCSnapshot`.
    unsafe { crate::pg::externs::XidInMVCCSnapshot(xid, snapshot.cast_mut()) }
}

#[inline]
pub unsafe fn sift_cseg_close(seg: *mut c_void) {
    // SAFETY: forwarded to `f1::leaf::segment_exports::sift_cseg_close`.
    unsafe { crate::leaf::segment_exports::sift_cseg_close(seg.cast()) };
}

#[inline]
pub unsafe fn sift_cseg_live_rows(seg: *const c_void) -> u64 {
    // SAFETY: forwarded to `f1::leaf::segment_exports::sift_cseg_live_rows`.
    unsafe { crate::leaf::segment_exports::sift_cseg_live_rows(seg.cast_mut().cast()) }
}

#[inline]
pub unsafe fn sift_cseg_preagg_bytes(seg: *const c_void) -> u64 {
    // SAFETY: forwarded to `f1::leaf::segment_exports::sift_cseg_preagg_bytes`.
    unsafe { crate::leaf::segment_exports::sift_cseg_preagg_bytes(seg.cast_mut().cast()) }
}

#[inline]
pub unsafe fn sift_cseg_ver_range(seg: *const c_void, lo: *mut u32, hi: *mut u32) {
    // SAFETY: forwarded to `f1::leaf::segment_exports::sift_cseg_ver_range`.
    unsafe { crate::leaf::segment_exports::sift_cseg_ver_range(seg.cast_mut().cast(), lo, hi) };
}

#[inline]
pub(crate) unsafe fn sift_horizon_removable(rel: *mut sift_abi::HostRel, xid: u64) -> bool {
    // SAFETY: forwarded to `sys::crt::host::runtime::sift_horizon_removable`.
    unsafe {
        crate::host::sift_horizon_removable(
            rel,
            sift_pg_core::sys::common::CFullTransactionId { value: xid },
        )
    }
}
