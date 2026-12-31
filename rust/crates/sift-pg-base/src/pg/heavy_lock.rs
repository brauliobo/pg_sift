//! PostgreSQL's heavy locks: a transaction holds them, and other sessions see them in `pg_locks`.

use super::{LockMode, PgError, RelFields, guard};
use sift_abi::HostRel;
use sift_pg_sys::pg::{self, LOCKTAG, LockRelId};

const DEFAULT_METHOD: u8 = 1;
const ADVISORY_METHOD: u8 = 2;

/// The locks that our own code takes on one part of a relation. Other sessions see the numbers.
#[derive(Clone, Copy, Debug)]
#[repr(u16)]
pub enum PartLock {
    Change = 0x51FA,
    Flush,
    Compact,
}

impl PartLock {
    pub fn of(self, rel: &HostRel, part_id: u64) -> HeavyLock {
        let name = HeavyLock::named(rel.lock_id(), part_id as u32, pg::LOCKTAG_ADVISORY).0;
        HeavyLock(LOCKTAG { locktag_field4: self as u16, locktag_lockmethodid: ADVISORY_METHOD, ..name })
    }
}

/// The name of what a heavy lock protects. It stays valid when the relation is closed.
#[derive(Clone, Copy, Debug)]
pub struct HeavyLock(LOCKTAG);

impl HeavyLock {
    /// One page number of a relation, which may lie past its end.
    pub const fn page(rel: LockRelId, block: u32) -> Self {
        Self::named(rel, block, pg::LOCKTAG_PAGE)
    }

    pub const fn extension(rel: LockRelId) -> Self {
        Self::named(rel, 0, pg::LOCKTAG_RELATION_EXTEND)
    }

    const fn named(rel: LockRelId, key: u32, of: i32) -> Self {
        Self(LOCKTAG {
            locktag_field1: rel.dbId,
            locktag_field2: rel.relId,
            locktag_field3: key,
            locktag_field4: 0,
            locktag_type: of as u8,
            locktag_lockmethodid: DEFAULT_METHOD,
        })
    }

    pub fn acquire(&self, mode: LockMode) -> Result<(), PgError> {
        self.request(mode, false).map(drop)
    }

    /// `false` when another session is in the way.
    pub fn try_acquire(&self, mode: LockMode) -> Result<bool, PgError> {
        self.request(mode, true)
    }

    /// Waits for the lock, and holds it until the result is dropped.
    pub fn hold(self, mode: LockMode) -> Result<HeldHeavyLock, PgError> {
        self.acquire(mode).map(|()| self.adopt(mode))
    }

    /// Takes over a lock that this transaction holds already: drop gives it back.
    pub const fn adopt(self, mode: LockMode) -> HeldHeavyLock {
        HeldHeavyLock { lock: self, mode }
    }

    /// Holds the lock until the result is dropped, or `None` when another session is in the way.
    pub fn try_hold(self, mode: LockMode) -> Result<Option<HeldHeavyLock>, PgError> {
        Ok(self.try_acquire(mode)?.then(|| self.adopt(mode)))
    }

    fn request(&self, mode: LockMode, no_wait: bool) -> Result<bool, PgError> {
        // SAFETY: the tag and the mode are valid, and the guard catches a deadlock or a cancel.
        let got = guard(|| unsafe { pg::LockAcquire(&self.0, mode.as_raw(), false, no_wait) })?;
        Ok(got != pg::LockAcquireResult::LOCKACQUIRE_NOT_AVAIL)
    }

    /// Gives back one of the times that this transaction took the lock.
    pub fn release(&self, mode: LockMode) {
        // SAFETY: the tag and the mode are valid. PostgreSQL only warns when the lock is not held.
        unsafe { pg::LockRelease(&self.0, mode.as_raw(), false) };
    }

    pub fn held(&self, mode: LockMode) -> bool {
        // SAFETY: it only looks in the table of this process.
        unsafe { pg::LockHeldByMe(&self.0, mode.as_raw(), false) }
    }
}

/// A heavy lock that drop gives back.
#[derive(Debug)]
#[must_use]
pub struct HeldHeavyLock {
    lock: HeavyLock,
    mode: LockMode,
}

impl HeldHeavyLock {
    /// Leaves the lock with the transaction, for a caller that releases it by name.
    pub fn keep(self) {
        core::mem::forget(self);
    }
}

impl Drop for HeldHeavyLock {
    fn drop(&mut self) {
        self.lock.release(self.mode);
    }
}
