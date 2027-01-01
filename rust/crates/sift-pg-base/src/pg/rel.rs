//! An open relation. PostgreSQL rebuilds its relation cache entry in place, so every read returns a copy.

use core::marker::PhantomData;
use core::mem::ManuallyDrop;
use core::ops::Deref;
use core::ptr::NonNull;
use sift_abi::HostRel;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::pg::NAMEDATALEN;
use sift_pg_sys::pg::{self, ForkNumber, LOCKMODE, NameData, Oid, RelFileLocator, Relation, RelationData};

use super::rel_kind::narrow;
use super::{LockMode, PgError, RelKind, SqlState, guard};

#[derive(Clone, Copy, Debug)]
pub struct TableColumn {
    pub type_id: u32,
    pub typmod: i32,
    pub len: i16,
    pub by_value: bool,
    pub dropped: bool,
    name: Name,
}

impl TableColumn {
    pub fn name(&self) -> &[u8] {
        self.name.as_bytes()
    }
}

#[derive(Clone, Copy, Debug)]
struct Name([u8; NAMEDATALEN]);

impl Name {
    fn new(name: &pg::NameData) -> Self {
        Self(name.data.map(|c| c as u8))
    }

    fn as_bytes(&self) -> &[u8] {
        self.0.split(|&b| b == 0).next().unwrap_or(&self.0)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct IndexShape {
    pub table: u32,
    pub columns: usize,
    pub keys: usize,
    pub unique: bool,
    pub nulls_not_distinct: bool,
    /// Whether writers must insert into it.
    pub ready: bool,
    /// Whether queries may use it.
    pub valid: bool,
}

/// What the running transaction has made of a relation.
#[derive(Clone, Copy, Debug)]
pub struct MadeHere {
    pub relation: bool,
    /// The file it has now.
    pub current_file: bool,
    /// The first file that replaced the one it had before the transaction.
    pub first_file: bool,
}

/// One column of an index.
#[derive(Clone, Copy, Debug)]
pub struct IndexKey {
    /// The column of the table, or 0 for an expression.
    pub attno: i16,
    pub collation: u32,
    pub options: i16,
}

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
    /// Whether PostgreSQL's own access method keeps the rows of a table.
    fn is_heap(&self) -> bool;
    /// The length of the main fork in pages.
    fn blocks(&self) -> Result<u32, PgError>;
    /// The same relation as one of the kind `R`, or the error 42809 for a relation of another kind.
    fn narrow<R: RelKind>(&self) -> Result<&R, PgError>;
    fn persistence(&self) -> u8;
    fn is_index(&self) -> bool {
        self.kind() == b'i'
    }
    fn is_temporary(&self) -> bool {
        self.persistence() == b't'
    }
    fn is_partition(&self) -> bool;
    /// The row count of the last `ANALYZE` or `VACUUM`, or -1.
    fn row_estimate(&self) -> f32;
    fn made_here(&self) -> MadeHere;
    fn needs_wal(&self) -> bool;
    fn access_method(&self) -> u32;
    fn column_count(&self) -> usize;
    /// Column `index`, counted from 0.
    fn column(&self, index: usize) -> Option<TableColumn>;
    fn index(&self) -> Option<IndexShape>;
    /// The table column of index column `index`, counted from 0; `None` also for a table.
    fn index_attno(&self, index: usize) -> Option<i16>;
    /// Key `index`, counted from 0; `None` for a column that is only included, and for a table.
    fn index_key(&self, index: usize) -> Option<IndexKey>;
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

fn entry(rel: &HostRel) -> &pg::RelationData {
    // SAFETY: an open relation has an initialized entry, and only this thread writes it.
    unsafe { &*rel.as_ptr().cast() }
}

fn class(rel: &HostRel) -> &pg::FormData_pg_class {
    // SAFETY: as in `entry`; an open relation has its row of pg_class.
    unsafe { &*entry(rel).rd_rel }
}

fn index_row(rel: &HostRel) -> Option<&pg::FormData_pg_index> {
    // SAFETY: as in `entry`; the row of pg_index is null or complete.
    unsafe { entry(rel).rd_index.as_ref() }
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

    #[inline]
    fn is_heap(&self) -> bool {
        // SAFETY: as in `kind`.
        unsafe { (*(*self.as_ptr().cast::<pg::RelationData>()).rd_rel).relam == pg::HEAP_TABLE_AM_OID }
    }

    fn blocks(&self) -> Result<u32, PgError> {
        // SAFETY: the relation is open.
        guard(|| unsafe { pg::RelationGetNumberOfBlocksInFork(self.as_ptr().cast(), ForkNumber::MAIN_FORKNUM) })
    }

    #[inline]
    fn narrow<R: RelKind>(&self) -> Result<&R, PgError> {
        narrow(self)
    }

    fn persistence(&self) -> u8 {
        class(self).relpersistence as u8
    }

    fn is_partition(&self) -> bool {
        class(self).relispartition
    }

    fn row_estimate(&self) -> f32 {
        class(self).reltuples
    }

    fn made_here(&self) -> MadeHere {
        let at = entry(self);
        MadeHere {
            relation: at.rd_createSubid != 0,
            current_file: at.rd_newRelfilelocatorSubid != 0,
            first_file: at.rd_firstRelfilelocatorSubid != 0,
        }
    }

    fn needs_wal(&self) -> bool {
        let made = self.made_here();
        // SAFETY: only the backend thread writes this global, and a relation is open only there.
        let archived = unsafe { (&raw const pg::wal_level).read() } >= pg::WAL_LEVEL_REPLICA;
        self.persistence() == b'p' && (archived || !(made.relation || made.first_file))
    }

    fn access_method(&self) -> u32 {
        class(self).relam
    }

    fn column_count(&self) -> usize {
        // SAFETY: an open relation has a descriptor.
        unsafe { (*entry(self).rd_att).natts as usize }
    }

    fn column(&self, index: usize) -> Option<TableColumn> {
        if index >= self.column_count() {
            return None;
        }
        // SAFETY: the descriptor has a column of this number.
        let at = unsafe { &*pg::TupleDescAttr(entry(self).rd_att, index) };
        Some(TableColumn {
            type_id: at.atttypid,
            typmod: at.atttypmod,
            len: at.attlen,
            by_value: at.attbyval,
            dropped: at.attisdropped,
            name: Name::new(&at.attname),
        })
    }

    fn index(&self) -> Option<IndexShape> {
        let at = index_row(self)?;
        Some(IndexShape {
            table: at.indrelid,
            columns: at.indnatts as usize,
            keys: at.indnkeyatts as usize,
            unique: at.indisunique,
            nulls_not_distinct: at.indnullsnotdistinct,
            ready: at.indisready,
            valid: at.indisvalid,
        })
    }

    fn index_attno(&self, index: usize) -> Option<i16> {
        if index >= self.index()?.columns {
            return None;
        }
        // SAFETY: `indkey` has one number for each column of the index.
        Some(unsafe { (&raw const (*entry(self).rd_index).indkey.values).cast::<i16>().add(index).read() })
    }

    fn index_key(&self, index: usize) -> Option<IndexKey> {
        if index >= self.index()?.keys {
            return None;
        }
        let (attno, at) = (self.index_attno(index)?, entry(self));
        // SAFETY: both arrays have one entry for each key.
        let (collation, options) = unsafe { (at.rd_indcollation.add(index).read(), at.rd_indoption.add(index).read()) };
        Some(IndexKey { attno, collation, options })
    }
}

/// A relation of the kind `R` that this value opened. Drop closes it and releases its lock.
///
/// It belongs to the current transaction. The functions that end a transaction are `unsafe`, and their
/// caller promises that no such value is left.
#[repr(C)]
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

    /// Takes over a relation that a function of ours opened. `None` for null.
    ///
    /// # Safety
    /// `rel` must be null, or open and locked in `lock`, and nobody else may close it.
    pub unsafe fn from_raw(rel: *mut HostRel, lock: LockMode) -> Option<Self> {
        NonNull::new(rel).map(|rel| Self { rel, unlock: lock, kind: PhantomData })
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
