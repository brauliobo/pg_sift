//! What Format 1 asks PostgreSQL about transactions and snapshots.
use crate::store::host::StoreTransaction;
use core::cell::Cell;
use core::ptr;
use sift_abi::pg::FROZEN_XID;
use sift_abi::xid::{xid_is_normal, xid_precedes};
use sift_abi::{HostRel, HostSnap};
use sift_host::SiftError;
use sift_pg_base::pg::guard;
use sift_pg_base::pg_leaf;
use sift_pg_sys::pg;
pub(crate) use sift_pg_sys::pg::SnapshotType;
sift_pg_base::pg_backend_local! {
    static LAST_COMMITTED: Cell<u32> = const { Cell::new(FROZEN_XID) };
}
/// The state of a transaction, for a snapshot or for everybody.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum XidStatus {
    Committed,
    /// The snapshot does not see it: it ran, or began later.
    NotSeen,
    Aborted,
    /// This transaction or one of its subtransactions.
    Own,
    Running,
}
pub(crate) fn is_own(xid: u32) -> bool {
    // SAFETY: a lookup in the state of this backend, which raises nothing.
    unsafe { pg::TransactionIdIsCurrentTransactionId(xid) }
}
pub(crate) fn has_own() -> bool {
    // SAFETY: as above.
    unsafe { pg::GetTopTransactionIdIfAny() != 0 }
}
pub(crate) fn did_commit(xid: u32) -> Result<bool, SiftError> {
    if xid == LAST_COMMITTED.get() {
        return Ok(true);
    }
    // SAFETY: a lookup in the commit log.
    let committed = guard(|| unsafe { pg::TransactionIdDidCommit(xid) })?;
    if committed {
        LAST_COMMITTED.set(xid);
    }
    Ok(committed)
}
pub(crate) fn did_abort(xid: u32) -> Result<bool, SiftError> {
    // SAFETY: a lookup in the commit log.
    Ok(guard(|| unsafe { pg::TransactionIdDidAbort(xid) })?)
}
pub(crate) fn in_progress(xid: u32) -> Result<bool, SiftError> {
    // SAFETY: a lookup in the list of running transactions.
    Ok(guard(|| unsafe { pg::TransactionIdIsInProgress(xid) })?)
}
/// The state for everybody: a transaction ends when it leaves the list of running ones.
pub(crate) fn status(xid: u32) -> Result<XidStatus, SiftError> {
    Ok(if is_own(xid) {
        XidStatus::Own
    } else if in_progress(xid)? {
        XidStatus::Running
    } else if did_commit(xid)? {
        XidStatus::Committed
    } else {
        XidStatus::Aborted
    })
}
pub(crate) fn aborted(xid: u32) -> Result<bool, SiftError> {
    Ok(status(xid)? == XidStatus::Aborted)
}
/// The state for an MVCC snapshot.
pub(crate) fn status_for(snap: &HostSnap, xid: u32) -> Result<XidStatus, SiftError> {
    Ok(if is_own(xid) {
        XidStatus::Own
    } else if is_running_in(snap, xid)? {
        XidStatus::NotSeen
    } else if did_commit(xid)? {
        XidStatus::Committed
    } else {
        XidStatus::Aborted
    })
}
/// Whether the commit log says that a transaction committed; `None` when it no longer holds it.
pub(crate) fn logged_commit(xid: u32) -> Result<Option<bool>, SiftError> {
    let mut call = pg_leaf!(StoreTransaction; n0: 0, n1: xid);
    // SAFETY: the lookup reads the number of a transaction.
    unsafe { call.try_call() }?;
    Ok(call.b0.then_some(call.b1))
}
/// Whether nobody needs the row versions that a transaction ended.
pub(crate) fn removable(rel: &HostRel, xid: u32) -> Result<bool, SiftError> {
    // SAFETY: the relation is open.
    Ok(!xid_is_normal(xid) || guard(|| unsafe { pg::GlobalVisCheckRemovableXid(relation(rel), xid) })?)
}
/// As [`removable`], with the horizon of a snapshot of the type `NON_VACUUMABLE`.
pub(crate) fn removable_for(snap: &HostSnap, xid: u32) -> Result<bool, SiftError> {
    if !xid_is_normal(xid) {
        return Ok(true);
    }
    let mut call = pg_leaf!(StoreTransaction; n0: 1, n1: xid, p0: ptr::from_ref(snap).cast_mut());
    // SAFETY: the snapshot is live and has a horizon.
    unsafe { call.try_call() }?;
    Ok(call.b0)
}
/// Records that a serializable transaction did not see what another one wrote.
pub(crate) fn conflict_out(rel: &HostRel, snap: &HostSnap, xid: u32) -> Result<(), SiftError> {
    // SAFETY: the relation is open and the snapshot is live.
    Ok(guard(|| unsafe { pg::CheckForSerializableConflictOut(relation(rel), xid, snapshot(snap)) })?)
}
fn relation(rel: &HostRel) -> pg::Relation {
    ptr::from_ref(rel).cast_mut().cast()
}
fn snapshot(snap: &HostSnap) -> pg::Snapshot {
    ptr::from_ref(snap).cast_mut().cast()
}
pub(crate) fn kind(snap: &HostSnap) -> SnapshotType {
    // SAFETY: the snapshot is live.
    unsafe { (*snapshot(snap)).snapshot_type }
}
pub(crate) fn is_mvcc(snap: &HostSnap) -> bool {
    kind(snap) == SnapshotType::SNAPSHOT_MVCC
}
/// The command whose own changes the snapshot does not see yet.
pub(crate) fn command(snap: &HostSnap) -> u32 {
    // SAFETY: the snapshot is live.
    unsafe { (*snapshot(snap)).curcid }
}
pub(crate) fn is_running_in(snap: &HostSnap, xid: u32) -> Result<bool, SiftError> {
    // SAFETY: the snapshot is live.
    let (xmin, xmax) = unsafe { ((*snapshot(snap)).xmin, (*snapshot(snap)).xmax) };
    if xid_precedes(xid, xmin) {
        return Ok(false);
    }
    // SAFETY: as above.
    Ok(!xid_precedes(xid, xmax) || guard(|| unsafe { pg::XidInMVCCSnapshot(xid, snapshot(snap)) })?)
}
/// The transactions and the speculative token that a dirty snapshot reports about the last row.
pub(crate) fn report(snap: &HostSnap, inserter: u32, deleter: u32, token: u32) {
    // SAFETY: the snapshot is live, and nothing holds a reference to its fields.
    unsafe {
        let snap = snapshot(snap);
        (*snap).xmin = inserter;
        (*snap).xmax = deleter;
        (*snap).speculativeToken = token;
    }
}
pub(crate) fn report_deleter(snap: &HostSnap, deleter: u32) {
    // SAFETY: as above.
    unsafe { (*snapshot(snap)).xmax = deleter };
}
