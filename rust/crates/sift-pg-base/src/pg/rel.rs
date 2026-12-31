//! An open relation. PostgreSQL rebuilds its relation cache entry in place, so every read returns a copy.

use core::marker::PhantomData;
use core::mem::ManuallyDrop;
use core::ops::Deref;
use core::ptr::NonNull;
use sift_abi::HostRel;
use sift_abi::ffi::CRelFileLocator;
use sift_pg_sys::pg::{self, ForkNumber, LOCKMODE, NameData, Oid, RelFileLocator, Relation, RelationData};

use super::rel_kind::narrow;
use super::{LockMode, PgError, RelKind, SqlState, guard};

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
    /// The same relation as one of the kind `R`, or the error 42809 for a relation of another kind.
    fn narrow<R: RelKind>(&self) -> Result<&R, PgError>;
}

/// What an open relation says about itself, copied.
pub(super) struct RelFacts {
    oid: u32,
    kind: u8,
    pub(super) method: u32,
    name: NameData,
    at: RelFileLocator,
    table: Option<u32>,
}

impl RelFacts {
    #[inline(always)]
    pub(super) fn of(rel: &HostRel) -> Self {
        // SAFETY: a `&HostRel` is an open relation. It has its row of pg_class, only an index has a row of pg_index, and
        // the reads end here.
        unsafe {
            let data = rel.as_ptr().cast::<RelationData>();
            let (class, index) = ((*data).rd_rel, sift_pg_sys::pg_relation_index(data.cast()));
            Self {
                oid: (*data).rd_id,
                kind: (*class).relkind as u8,
                method: (*class).relam,
                name: (*class).relname,
                at: (*data).rd_locator,
                table: (!index.is_null()).then(|| sift_pg_sys::pg_pg_index_indrelid(index)),
            }
        }
    }
}

impl RelFields for HostRel {
    #[inline]
    fn oid(&self) -> u32 {
        RelFacts::of(self).oid
    }

    #[inline]
    fn kind(&self) -> u8 {
        RelFacts::of(self).kind
    }

    fn name(&self) -> String {
        let name = RelFacts::of(self).name.data.map(|c| c as u8);
        String::from_utf8_lossy(name.split(|&c| c == 0).next().unwrap_or_default()).into_owned()
    }

    #[inline]
    fn locator(&self) -> CRelFileLocator {
        let at = RelFacts::of(self).at;
        CRelFileLocator { spc_oid: at.spcOid, db_oid: at.dbOid, rel_number: at.relNumber }
    }

    #[inline]
    fn lock_id(&self) -> pg::LockRelId {
        // SAFETY: as above.
        unsafe { (*self.as_ptr().cast::<pg::RelationData>()).rd_lockInfo.lockRelId }
    }

    #[inline]
    fn indexed_table(&self) -> Option<u32> {
        RelFacts::of(self).table
    }

    fn blocks(&self) -> Result<u32, PgError> {
        // SAFETY: the relation is open.
        guard(|| unsafe { pg::RelationGetNumberOfBlocksInFork(self.as_ptr().cast(), ForkNumber::MAIN_FORKNUM) })
    }

    #[inline]
    fn narrow<R: RelKind>(&self) -> Result<&R, PgError> {
        narrow(self)
    }
}

/// A relation of the kind `R` that this value opened. Drop closes it and releases its lock.
///
/// It belongs to the current transaction. The functions that end a transaction are `unsafe`, and their
/// caller promises that no such value is left.
#[derive(Debug)]
pub struct OpenRel<R: RelKind = HostRel> {
    rel: NonNull<HostRel>,
    unlock: LockMode,
    kind: PhantomData<(R, *mut ())>,
}

impl<R: RelKind> OpenRel<R> {
    /// Opens a relation. One of another kind is closed again and refused.
    pub fn open(oid: u32, lock: LockMode) -> Result<Self, PgError> {
        Self::opened(pg::relation_open, oid, lock)?
            .ok_or_else(|| sift_host::SiftError::invariant(format!("relation {oid} was not opened")).into())
    }

    /// `None` when the relation does not exist any more.
    pub fn existing(oid: u32, lock: LockMode) -> Result<Option<Self>, PgError> {
        Self::opened(pg::try_relation_open, oid, lock)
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

    /// Gives the open relation away. Its lock stays until the transaction ends.
    pub fn into_raw(self) -> *mut HostRel {
        ManuallyDrop::new(self).rel.as_ptr()
    }
    fn opened(
        with: unsafe extern "C-unwind" fn(Oid, LOCKMODE) -> Relation,
        oid: u32,
        lock: LockMode,
    ) -> Result<Option<Self>, PgError> {
        // SAFETY: the functions above take any object id, and raise for one that they refuse.
        let rel = guard(|| unsafe { with(oid, lock.as_raw()) })?;
        let Some(rel) = NonNull::new(rel.cast()) else { return Ok(None) };
        let open = Self { rel, unlock: lock, kind: PhantomData };
        // SAFETY: `open` holds the relation open, and closes it when the kind is refused.
        narrow::<R>(unsafe { rel.as_ref() })?;
        Ok(Some(open))
    }
}

impl OpenRel {
    /// Opens a relation that this transaction has locked already.
    pub fn locked(oid: u32) -> Result<Self, PgError> {
        // SAFETY: it takes any object id, and gives null for a relation that does not exist.
        let rel = guard(|| unsafe { pg::RelationIdGetRelation(oid) })?;
        let rel = NonNull::new(rel.cast())
            .ok_or_else(|| PgError::new(SqlState::new(b"42P01"), format!("relation with OID {oid} does not exist")))?;
        Ok(Self { rel, unlock: LockMode::NO_LOCK, kind: PhantomData })
    }

    /// Takes over a relation that C code has opened, `None` for null. Its lock stays until the transaction ends.
    ///
    /// # Safety
    /// The caller owns one open of the relation and gives it away.
    pub unsafe fn from_open(rel: *mut HostRel) -> Option<Self> {
        NonNull::new(rel).map(|rel| Self { rel, unlock: LockMode::NO_LOCK, kind: PhantomData })
    }
}

impl<R: RelKind> Deref for OpenRel<R> {
    type Target = R;

    #[inline]
    fn deref(&self) -> &R {
        // SAFETY: this value holds the relation open, and `opened` has checked its kind.
        unsafe { self.rel.cast().as_ref() }
    }
}

impl<R: RelKind> Drop for OpenRel<R> {
    fn drop(&mut self) {
        // SAFETY: this value owns one open of the relation, and closing what is open raises nothing.
        unsafe { pg::relation_close(self.rel.as_ptr().cast(), self.unlock.as_raw()) }
    }
}
