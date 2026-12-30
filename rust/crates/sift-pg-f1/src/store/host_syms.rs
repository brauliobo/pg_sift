pub(crate) use crate::bm25::pg_b::exports_plan::sift_maintenance_busy;
pub(crate) use crate::host::{sift_maint_standby_info, sift_maint_unlock, sift_wt_abort};
pub(crate) use crate::pg::externs::sift_pg_lock_buffer as LockBuffer;
pub(crate) use crate::pg::externs::{
    GetCurrentCommandId, GetTopFullTransactionIdIfAny, GetTopTransactionIdIfAny, IsInParallelMode,
    MemoryContextDelete, MemoryContextReset, TransactionIdIsCurrentTransactionId, UnlockPage,
};
pub use crate::pg::externs::{
    GetCurrentTimestamp, RecoveryInProgress, ReleaseBuffer, UnlockReleaseBuffer, bms_free,
    hash_destroy,
};
use core::ffi::c_void;
use sift_abi::handles::SiftColSegment;
#[inline]
pub unsafe fn xid_in_mvcc_snapshot(xid: u32, snapshot: *const sift_abi::HostSnap) -> bool {
    unsafe { crate::pg::externs::XidInMVCCSnapshot(xid, snapshot.cast_mut()) }
}
#[inline]
pub unsafe fn sift_cseg_close(seg: *mut SiftColSegment) {
    unsafe { crate::leaf::segment_exports::sift_cseg_close(seg.cast()) };
}
#[inline]
pub unsafe fn sift_cseg_live_rows(seg: *const c_void) -> u64 {
    unsafe {
        crate::leaf::segment_exports::sift_cseg_live_rows(
            seg.cast::<sift_pg_col::host::types::SiftColSegmentC>()
                .cast_mut(),
        )
    }
}
#[inline]
pub unsafe fn sift_cseg_preagg_bytes(seg: *const c_void) -> u64 {
    unsafe {
        crate::leaf::segment_exports::sift_cseg_preagg_bytes(
            seg.cast::<sift_pg_col::host::types::SiftColSegmentC>()
                .cast_mut(),
        )
    }
}
#[inline]
pub unsafe fn sift_cseg_ver_range(seg: *const c_void, lo: *mut u32, hi: *mut u32) {
    unsafe {
        crate::leaf::segment_exports::sift_cseg_ver_range(
            seg.cast::<sift_pg_col::host::types::SiftColSegmentC>()
                .cast_mut(),
            lo,
            hi,
        )
    };
}
#[inline]
pub(crate) unsafe fn sift_horizon_removable(rel: *mut sift_abi::HostRel, xid: u64) -> bool {
    unsafe {
        crate::host::sift_horizon_removable(
            rel,
            sift_pg_core::sys::common::CFullTransactionId { value: xid },
        )
    }
}
