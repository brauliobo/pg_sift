//! Snapshots. A `&HostSnap` is one that stays registered or active while the reference lives.

use core::marker::PhantomData;
use core::mem::ManuallyDrop;
use core::ops::Deref;
use core::ptr::NonNull;
use sift_abi::HostSnap;
use sift_pg_sys::pg;

use super::{PgError, guard};

/// What we ask a snapshot.
pub trait SnapFields {
    /// Whether the transaction counts as running: it had not ended when the snapshot was taken.
    fn is_running(&self, xid: u32) -> Result<bool, PgError>;
    fn register(&self) -> Result<RegisteredSnap, PgError>;
}

impl SnapFields for HostSnap {
    fn is_running(&self, xid: u32) -> Result<bool, PgError> {
        // SAFETY: a `&HostSnap` is a live snapshot.
        guard(|| unsafe { pg::XidInMVCCSnapshot(xid, self.as_ptr().cast()) })
    }

    fn register(&self) -> Result<RegisteredSnap, PgError> {
        // SAFETY: as above.
        RegisteredSnap::new(|| unsafe { pg::RegisterSnapshot(self.as_ptr().cast()) })
    }
}

/// The active snapshot, `None` without one: `GetActiveSnapshot` alone reads through a null entry then.
pub fn active_snapshot() -> Result<Option<NonNull<HostSnap>>, PgError> {
    // SAFETY: both functions only read the state of this backend.
    guard(|| unsafe { pg::ActiveSnapshotSet().then(|| NonNull::new(pg::GetActiveSnapshot().cast())).flatten() })
}

/// A snapshot that this value registered. Drop gives it back.
///
/// It belongs to the current transaction, like [`OpenRel`](super::OpenRel).
#[derive(Debug)]
#[repr(transparent)]
pub struct RegisteredSnap(NonNull<HostSnap>, PhantomData<*mut ()>);

impl RegisteredSnap {
    /// Sees everything that is committed now.
    pub fn latest() -> Result<Self, PgError> {
        // SAFETY: the new snapshot is valid until the next one, and is registered before.
        Self::new(|| unsafe { pg::RegisterSnapshot(pg::GetLatestSnapshot()) })
    }

    /// The snapshot of the transaction, or of the statement at READ COMMITTED.
    pub fn transaction() -> Result<Self, PgError> {
        // SAFETY: as above.
        Self::new(|| unsafe { pg::RegisterSnapshot(pg::GetTransactionSnapshot()) })
    }

    /// What a maintenance step reads with: everything that is committed now. A parallel worker, which may take no new
    /// snapshot, gets the active one, and `None` without one.
    pub fn fresh() -> Result<Option<Self>, PgError> {
        // SAFETY: both functions only read the state of this backend.
        if !unsafe { pg::IsInParallelMode() } {
            return Self::latest().map(Some);
        }
        // SAFETY: as above.
        if !unsafe { pg::ActiveSnapshotSet() } {
            return Ok(None);
        }
        // SAFETY: the active snapshot is valid until it is popped, and is registered before.
        Self::new(|| unsafe { pg::RegisterSnapshot(pg::GetActiveSnapshot()) }).map(Some)
    }

    /// Gives the registration away.
    pub fn into_raw(self) -> *mut HostSnap {
        ManuallyDrop::new(self).0.as_ptr()
    }

    fn new(register: impl FnOnce() -> pg::Snapshot) -> Result<Self, PgError> {
        NonNull::new(guard(register)?.cast())
            .map(|snap| Self(snap, PhantomData))
            .ok_or_else(|| sift_host::SiftError::invariant("PostgreSQL registered no snapshot").into())
    }
}

impl Deref for RegisteredSnap {
    type Target = HostSnap;

    #[inline]
    fn deref(&self) -> &HostSnap {
        // SAFETY: this value keeps the snapshot registered.
        unsafe { self.0.as_ref() }
    }
}

impl Drop for RegisteredSnap {
    fn drop(&mut self) {
        // SAFETY: this value owns one registration, and giving it back raises nothing.
        unsafe { pg::UnregisterSnapshot(self.0.as_ptr().cast()) }
    }
}
