//! An open relation. PostgreSQL rebuilds its relation cache entry in place, so every read returns a copy.

use core::ffi::CStr;
use core::marker::PhantomData;
use core::ops::Deref;
use core::ptr::NonNull;
use sift_abi::HostRel;
use sift_abi::ffi::CRelFileLocator;
use sift_pg_sys::pg::{self, ForkNumber, LOCKMODE, Oid, Relation};

use super::{LockMode, PgError, SqlState, guard};

/// What we ask an open relation. A `&HostRel` is one that stays open while the reference lives.
pub trait RelFields {
    fn oid(&self) -> u32;
    fn kind(&self) -> u8;
    fn name(&self) -> String;
    fn locator(&self) -> CRelFileLocator;
    /// The name of the relation in PostgreSQL's table of heavy locks.
    fn lock_id(&self) -> pg::LockRelId;
    /// The table of an index, or `None` for any other relation.
    fn indexed_table(&self) -> Option<u32>;
    /// The length of the main fork in pages.
    fn blocks(&self) -> Result<u32, PgError>;
}

impl RelFields for HostRel {
    #[inline]
    fn oid(&self) -> u32 {
        // SAFETY: a `&HostRel` is an open relation, and the read ends here.
        unsafe { pg::RelationGetRelid(self.as_ptr().cast()) }
    }

    #[inline]
    fn kind(&self) -> u8 {
        // SAFETY: as above; an open relation has its row of pg_class.
        unsafe { (*(*self.as_ptr().cast::<pg::RelationData>()).rd_rel).relkind as u8 }
    }

    fn name(&self) -> String {
        // SAFETY: as above; a name ends with a zero byte and is copied.
        unsafe { CStr::from_ptr(pg::RelationGetRelationName(self.as_ptr().cast())) }.to_string_lossy().into_owned()
    }

    #[inline]
    fn locator(&self) -> CRelFileLocator {
        // SAFETY: as above.
        let at = unsafe { (*self.as_ptr().cast::<pg::RelationData>()).rd_locator };
        CRelFileLocator { spc_oid: at.spcOid, db_oid: at.dbOid, rel_number: at.relNumber }
    }

    #[inline]
    fn lock_id(&self) -> pg::LockRelId {
        // SAFETY: as above.
        unsafe { (*self.as_ptr().cast::<pg::RelationData>()).rd_lockInfo.lockRelId }
    }

    #[inline]
    fn indexed_table(&self) -> Option<u32> {
        // SAFETY: as above; only an index has a row of pg_index.
        unsafe {
            let index = sift_pg_sys::pg_relation_index(self.as_ptr().cast());
            (!index.is_null()).then(|| sift_pg_sys::pg_pg_index_indrelid(index))
        }
    }

    fn blocks(&self) -> Result<u32, PgError> {
        // SAFETY: as above.
        guard(|| unsafe { pg::RelationGetNumberOfBlocksInFork(self.as_ptr().cast(), ForkNumber::MAIN_FORKNUM) })
    }
}

/// A relation that this value opened. Drop closes it and releases its lock.
///
/// It belongs to the current transaction. The functions that end a transaction are `unsafe`, and their
/// caller promises that no such value is left.
#[derive(Debug)]
pub struct OpenRel {
    rel: NonNull<HostRel>,
    unlock: LockMode,
    backend: PhantomData<*mut ()>,
}

impl OpenRel {
    /// Opens a table, a view or a partitioned table. An index is refused.
    pub fn table(oid: u32, lock: LockMode) -> Result<Self, PgError> {
        Self::of_kind(oid, lock, "is not a table", |kind| !matches!(kind, b'i' | b'I' | b'c'))
    }

    /// Opens an index. Any other relation is refused.
    pub fn index(oid: u32, lock: LockMode) -> Result<Self, PgError> {
        Self::of_kind(oid, lock, "is not an index", |kind| matches!(kind, b'i' | b'I'))
    }

    pub fn any(oid: u32, lock: LockMode) -> Result<Self, PgError> {
        Self::opened(pg::relation_open, oid, lock)?
            .ok_or_else(|| sift_host::SiftError::invariant(format!("relation {oid} was not opened")).into())
    }

    /// `None` when the relation does not exist any more.
    pub fn existing(oid: u32, lock: LockMode) -> Result<Option<Self>, PgError> {
        Self::opened(pg::try_relation_open, oid, lock)
    }

    /// Opens a relation that this transaction has locked already.
    pub fn locked(oid: u32) -> Result<Self, PgError> {
        // SAFETY: it takes any object id, and gives null for a relation that does not exist.
        let rel = guard(|| unsafe { pg::RelationIdGetRelation(oid) })?;
        let rel = NonNull::new(rel.cast())
            .ok_or_else(|| PgError::new(SqlState::new(b"42P01"), format!("relation with OID {oid} does not exist")))?;
        Ok(Self { rel, unlock: LockMode::NO_LOCK, backend: PhantomData })
    }

    /// Closes the relation and keeps its lock until the transaction ends.
    pub fn keep_lock(self) {
        drop(self.locked_to_commit());
    }

    /// The same open relation, whose lock now stays until the transaction ends.
    pub fn locked_to_commit(mut self) -> Self {
        self.unlock = LockMode::NO_LOCK;
        self
    }

    /// Takes over a relation that C code has opened, `None` for null. Its lock stays until the transaction ends.
    ///
    /// # Safety
    /// The caller owns one open of the relation and gives it away.
    pub unsafe fn from_open(rel: *mut HostRel) -> Option<Self> {
        NonNull::new(rel).map(|rel| Self { rel, unlock: LockMode::NO_LOCK, backend: PhantomData })
    }

    /// PostgreSQL raises for a wrong kind after it has opened the relation, which then stays open. Here it is closed.
    fn of_kind(oid: u32, lock: LockMode, wrong: &str, right: impl Fn(u8) -> bool) -> Result<Self, PgError> {
        let rel = Self::any(oid, lock)?;
        if right(rel.kind()) {
            return Ok(rel);
        }
        Err(PgError::new(SqlState::new(b"42809"), format!("relation \"{}\" {wrong}", rel.name())))
    }

    fn opened(
        with: unsafe extern "C-unwind" fn(Oid, LOCKMODE) -> Relation,
        oid: u32,
        lock: LockMode,
    ) -> Result<Option<Self>, PgError> {
        // SAFETY: the functions above take any object id, and raise for one that they refuse.
        let rel = guard(|| unsafe { with(oid, lock.as_raw()) })?;
        Ok(NonNull::new(rel.cast()).map(|rel| Self { rel, unlock: lock, backend: PhantomData }))
    }
}

impl Deref for OpenRel {
    type Target = HostRel;

    #[inline]
    fn deref(&self) -> &HostRel {
        // SAFETY: this value holds the relation open.
        unsafe { self.rel.as_ref() }
    }
}

impl Drop for OpenRel {
    fn drop(&mut self) {
        // SAFETY: this value owns one open of the relation, and closing what is open raises nothing.
        unsafe { pg::relation_close(self.rel.as_ptr().cast(), self.unlock.as_raw()) }
    }
}
