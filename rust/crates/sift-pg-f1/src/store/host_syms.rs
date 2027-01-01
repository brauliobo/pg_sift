pub(crate) use crate::bm25::pg_b::exports_plan::sift_maintenance_busy;
pub(crate) use crate::host::{sift_maint_standby_info, sift_maint_unlock, sift_wt_abort};
pub(crate) use crate::pg::externs::{
    GetCurrentCommandId, GetTopFullTransactionIdIfAny, IsInParallelMode, MemoryContextDelete, MemoryContextReset,
    UnlockPage,
};
pub use crate::pg::externs::{GetCurrentTimestamp, RecoveryInProgress, bms_free, hash_destroy};
pub(crate) use crate::pg::pages::lock_buffer as LockBuffer;
#[inline]
pub unsafe fn xid_in_mvcc_snapshot(xid: u32, snapshot: &sift_abi::HostSnap) -> bool {
    unsafe { crate::pg::externs::XidInMVCCSnapshot(xid, snapshot.as_ptr()) }
}
#[inline]
pub(crate) fn sift_horizon_removable(rel: &sift_abi::HostRel, xid: u64) -> bool {
    unsafe {
        crate::host::sift_horizon_removable(rel.as_ptr(), sift_pg_core::sys::common::CFullTransactionId { value: xid })
    }
}
