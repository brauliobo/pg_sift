//! Direct Rust forwarders replacing former `extern "C"` self-FFI declarations in `f1::store::host`.

use core::ffi::c_void;

pub(crate) use crate::bm25::pg_b::exports_plan::sift_maintenance_busy;
pub(crate) use crate::pg::externs::{
    BufferGetBlockNumber, GetCurrentCommandId, GetCurrentTimestamp, GetTopFullTransactionIdIfAny,
    GetTopTransactionIdIfAny, IsInParallelMode, MemoryContextDelete, MemoryContextReset,
    RecoveryInProgress, ReleaseBuffer, TransactionIdIsCurrentTransactionId, UnlockPage,
    UnlockReleaseBuffer, bms_free, hash_destroy, sift_pg_lock_buffer as LockBuffer,
};
pub(crate) use crate::sys::crt::host::io_stream::sift_wt_abort;
pub(crate) use crate::sys::maint::core_ops::sift_maint_unlock;
pub(crate) use crate::sys::maint::pace_crash::sift_maint_standby_info;

#[inline]
pub(crate) unsafe fn XidInMVCCSnapshot(xid: u32, snapshot: *const c_void) -> bool {
    // SAFETY: forwarded to PG `XidInMVCCSnapshot`.
    unsafe { crate::pg::externs::XidInMVCCSnapshot(xid, snapshot.cast_mut()) }
}

#[inline]
pub(crate) unsafe fn sift_cseg_close(seg: *mut c_void) {
    // SAFETY: forwarded to `f1::leaf::b1_exports::sift_cseg_close`.
    unsafe { crate::f1::leaf::b1_exports::sift_cseg_close(seg.cast()) };
}

#[inline]
pub(crate) unsafe fn sift_cseg_live_rows(seg: *const c_void) -> u64 {
    // SAFETY: forwarded to `f1::leaf::b1_exports::sift_cseg_live_rows`.
    unsafe { crate::f1::leaf::b1_exports::sift_cseg_live_rows(seg.cast_mut().cast()) }
}

#[inline]
pub(crate) unsafe fn sift_cseg_preagg_bytes(seg: *const c_void) -> u64 {
    // SAFETY: forwarded to `f1::leaf::b1_exports::sift_cseg_preagg_bytes`.
    unsafe { crate::f1::leaf::b1_exports::sift_cseg_preagg_bytes(seg.cast_mut().cast()) }
}

#[inline]
pub(crate) unsafe fn sift_cseg_ver_range(seg: *const c_void, lo: *mut u32, hi: *mut u32) {
    // SAFETY: forwarded to `f1::leaf::b1_exports::sift_cseg_ver_range`.
    unsafe { crate::f1::leaf::b1_exports::sift_cseg_ver_range(seg.cast_mut().cast(), lo, hi) };
}

#[inline]
pub(crate) unsafe fn sift_cseg_net_has(seg: *const c_void, u: u32, ndead: u32) -> bool {
    // SAFETY: forwarded to `f1::leaf::b1_exports::sift_cseg_net_has`.
    unsafe { crate::f1::leaf::b1_exports::sift_cseg_net_has(seg.cast_mut().cast(), u, ndead) }
}

#[inline]
pub(crate) unsafe fn sift_cseg_net_due(seg: *const c_void) -> bool {
    // SAFETY: forwarded to `f1::leaf::b1_exports::sift_cseg_net_due`.
    unsafe { crate::f1::leaf::b1_exports::sift_cseg_net_due(seg.cast_mut().cast()) }
}

#[inline]
pub(crate) unsafe fn sift_horizon_removable(rel: *mut c_void, xid: u64) -> bool {
    // SAFETY: forwarded to `sys::crt::host::runtime::sift_horizon_removable`.
    unsafe {
        crate::sys::crt::host::runtime::sift_horizon_removable(
            rel,
            crate::sys::crt::CFullTransactionId { value: xid },
        )
    }
}
