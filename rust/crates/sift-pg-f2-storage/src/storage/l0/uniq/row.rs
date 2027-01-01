//! The rows that a unique index refers to, and their keys.

use crate::f2::storage::l0::uniq::CItemPointerData;
use crate::f2::storage::l0::uniq::key::{UniqueKey, UniqueKeyValues, UniqueScanKeys};
use crate::f2::storage::l0::uniq::plan::UniquePlan;
use core::cell::UnsafeCell;
use core::marker::PhantomData;
use core::ptr::{self, NonNull};
use sift_abi::{HostMemCtx, HostRel, PgIndexInfo};
use sift_host::SiftError;
use sift_pg_base::kept;
use sift_pg_base::pg::{McxtOps as _, McxtRef, RelFields as _, guard};
use sift_pg_sys::pg::{
    self, EState, IndexFetchTableData, IndexInfo, IndexScanDescData, ItemPointerData, ScanDirection, Snapshot,
    SnapshotData, SnapshotType, TupleTableSlot,
};
use sift_pg_sys::version;

const MAX: usize = pg::INDEX_MAX_KEYS as usize;

const fn address(at: ItemPointerData) -> CItemPointerData {
    CItemPointerData { bi_hi: at.ip_blkid.bi_hi, bi_lo: at.ip_blkid.bi_lo, ip_posid: at.ip_posid }
}

fn no<T>(what: &str) -> Result<T, SiftError> {
    Err(SiftError::invariant(format!("PostgreSQL made no {what}")))
}

/// What a reader of the table sees.
#[derive(Clone, Copy)]
pub(super) enum Seen<'a> {
    /// Every version, also the dead ones.
    All,
    /// What this transaction sees right now.
    Own,
    /// What is committed or still running. Tells which transaction runs.
    Dirty(&'a DirtySnapshot),
}

pub(super) struct DirtySnapshot(UnsafeCell<SnapshotData>);

/// The transaction that has to end before a row counts, and its token when it can still take the row back.
#[derive(Clone, Copy)]
pub(super) struct RunningXact {
    pub(super) xid: u32,
    pub(super) token: u32,
}

impl DirtySnapshot {
    pub(super) fn new() -> Self {
        // SAFETY: PostgreSQL never changes this snapshot, whose only content is its type.
        let any = unsafe { pg::SnapshotAnyData };
        Self(UnsafeCell::new(SnapshotData { snapshot_type: SnapshotType::SNAPSHOT_DIRTY, ..any }))
    }

    /// The running transaction that wrote or deleted the row that was read last.
    pub(super) fn running(&self) -> Option<RunningXact> {
        // SAFETY: PostgreSQL writes the snapshot only while it reads a row.
        let SnapshotData { xmin, xmax, speculativeToken: token, .. } = unsafe { *self.0.get() };
        [xmin, xmax].into_iter().find(|&xid| xid != 0).map(|xid| RunningXact { xid, token })
    }
}

impl Seen<'_> {
    fn snapshot(self) -> Snapshot {
        match self {
            Self::All => &raw mut pg::SnapshotAnyData,
            Self::Own => &raw mut pg::SnapshotSelfData,
            Self::Dirty(dirty) => dirty.0.get(),
        }
    }
}

/// The address of a row whose versions are read one after the other.
#[derive(Clone, Copy, Debug)]
pub(super) struct Versions {
    at: ItemPointerData,
    again: bool,
    ended: bool,
}

impl Versions {
    pub(super) fn new(tid: CItemPointerData) -> Self {
        let ip_blkid = pg::BlockIdData { bi_hi: tid.bi_hi, bi_lo: tid.bi_lo };
        Self { at: ItemPointerData { ip_blkid, ip_posid: tid.ip_posid }, again: false, ended: false }
    }
}

/// A slot that nobody else uses. Drop frees it.
#[derive(Debug)]
pub(super) struct ExecutorSlot(NonNull<TupleTableSlot>);

impl ExecutorSlot {
    /// # Safety
    /// `make` makes a new slot, or raises an error.
    pub(super) unsafe fn new(make: impl FnOnce() -> *mut TupleTableSlot) -> Result<Self, SiftError> {
        NonNull::new(guard(make)?).map_or_else(|| no("slot"), |slot| Ok(Self(slot)))
    }

    pub(super) const fn as_ptr(&self) -> *mut TupleTableSlot {
        self.0.as_ptr()
    }
}

impl Drop for ExecutorSlot {
    fn drop(&mut self) {
        let slot = self.as_ptr();
        // SAFETY: this value owns the slot.
        keep(guard(|| unsafe { pg::ExecDropSingleTupleTableSlot(slot) }));
    }
}

/// A slot for the rows of one table.
struct SlotRow<'a> {
    slot: ExecutorSlot,
    table: &'a HostRel,
}

impl<'a> SlotRow<'a> {
    fn new(table: &'a HostRel) -> Result<Self, SiftError> {
        // SAFETY: the table is open.
        let slot = unsafe { ExecutorSlot::new(|| pg::table_slot_create(table.as_ptr().cast(), ptr::null_mut()))? };
        Ok(Self { slot, table })
    }

    const fn row(&mut self) -> IndexedRow<'_> {
        IndexedRow { slot: self.slot.0, table: self.table }
    }
}

pub(super) fn keep(ended: Result<(), sift_pg_base::pg::PgError>) {
    if let Err(error) = ended {
        kept::keep(error.into());
    }
}

/// A row in a slot, until the slot gets the next one.
pub(super) struct IndexedRow<'a> {
    slot: NonNull<TupleTableSlot>,
    table: &'a HostRel,
}

impl IndexedRow<'_> {
    pub(super) fn tid(&self) -> CItemPointerData {
        // SAFETY: the slot is live and holds a row of a table.
        address(unsafe { (*self.slot.as_ptr()).tts_tid })
    }
}

/// Reads rows of a table by their address. Drop ends it.
pub(super) struct TableFetch<'a> {
    fetch: NonNull<IndexFetchTableData>,
    slot: SlotRow<'a>,
}

impl<'a> TableFetch<'a> {
    pub(super) fn new(table: &'a HostRel) -> Result<Self, SiftError> {
        let slot = SlotRow::new(table)?;
        // SAFETY: the table is open.
        let fetch = guard(|| unsafe { pg::table_index_fetch_begin(table.as_ptr().cast()) })?;
        NonNull::new(fetch).map_or_else(|| no("table fetch"), |fetch| Ok(Self { fetch, slot }))
    }

    /// The next version of a row that the reader sees.
    pub(super) fn next(&mut self, row: &mut Versions, seen: Seen<'_>) -> Result<Option<IndexedRow<'_>>, SiftError> {
        if row.ended {
            return Ok(None);
        }
        let (fetch, slot, snapshot) = (self.fetch.as_ptr(), self.slot.slot.as_ptr(), seen.snapshot());
        let Versions { at, again, .. } = row;
        let mut dead = false;
        let all_dead = &raw mut dead;
        // SAFETY: the fetch and the slot belong to the open table, and the snapshot is live.
        let found = guard(|| unsafe { pg::table_index_fetch_tuple(fetch, at, snapshot, slot, again, all_dead) })?;
        row.ended = !found || !row.again;
        Ok(found.then(|| self.slot.row()))
    }
}

impl Drop for TableFetch<'_> {
    fn drop(&mut self) {
        let fetch = self.fetch.as_ptr();
        // SAFETY: this value owns the fetch.
        keep(guard(|| unsafe { pg::table_index_fetch_end(fetch) }));
    }
}

/// How the key of a row is made, for one index. It lives in the memory that it was made with.
pub(super) struct KeyReader {
    pub(super) key: UniqueKey,
    index: u32,
    info: NonNull<IndexInfo>,
    /// Only for an index with expressions.
    estate: Option<NonNull<EState>>,
}

impl KeyReader {
    /// # Safety
    /// `info` belongs to the index. It and `memory` live at least as long as the reader is used.
    pub(super) unsafe fn new(index: &HostRel, info: &PgIndexInfo, memory: McxtRef<'_>) -> Result<Self, SiftError> {
        let info: NonNull<IndexInfo> = NonNull::from(info).cast();
        // SAFETY: the caller vouches for the memory and the info.
        unsafe {
            let key = UniqueKey::new(index, memory)?;
            let computed = !info.as_ref().ii_Expressions.is_null();
            let estate =
                if computed { memory.switch(|| guard(|| pg::CreateExecutorState()))? } else { ptr::null_mut() };
            Ok(Self { key, index: index.oid(), info, estate: NonNull::new(estate) })
        }
    }

    /// Reads the index from its catalog.
    pub(super) fn open<'a>(index: &HostRel, memory: McxtRef<'a>) -> Result<ScopedReader<'a>, SiftError> {
        // SAFETY: the index is open, and what the reader needs lives as long as the memory.
        unsafe {
            let info = memory.switch(|| guard(|| pg::BuildIndexInfo(index.as_ptr().cast())))?;
            let Some(info) = info.cast::<PgIndexInfo>().as_ref() else { return no("index description") };
            Ok(ScopedReader { reader: Self::new(index, info, memory)?, memory: PhantomData })
        }
    }

    pub(super) fn rows<'a>(&'a self, index: &'a HostRel, table: &'a HostRel) -> Result<KeyRows<'a>, SiftError> {
        if index.oid() != self.index || index.indexed_table() != Some(table.oid()) {
            return Err(SiftError::invariant("the keys of an index are read for another one"));
        }
        Ok(KeyRows { reader: self, index, table })
    }
}

/// A reader that cannot outlive its memory.
pub(super) struct ScopedReader<'a> {
    reader: KeyReader,
    memory: PhantomData<&'a HostMemCtx>,
}

impl core::ops::Deref for ScopedReader<'_> {
    type Target = KeyReader;

    fn deref(&self) -> &KeyReader {
        &self.reader
    }
}

/// The rows of the table of a unique index.
#[derive(Clone, Copy)]
pub(super) struct KeyRows<'a> {
    pub(super) reader: &'a KeyReader,
    pub(super) index: &'a HostRel,
    pub(super) table: &'a HostRel,
}

impl KeyRows<'_> {
    /// Lets `read` have the key of a row.
    pub(super) fn with_key<R>(
        &self,
        row: &IndexedRow<'_>,
        read: impl FnOnce(UniqueKeyValues<'_>) -> Result<R, SiftError>,
    ) -> Result<R, SiftError> {
        let KeyReader { key, info, estate, .. } = self.reader;
        if row.table.oid() != self.table.oid() {
            return Err(SiftError::invariant("a row of another table has no key in this index"));
        }
        let (mut values, mut nulls) = ([0; MAX], [true; MAX]);
        let (slot, to, to_null) = (row.slot.as_ptr(), &mut values, &mut nulls);
        // SAFETY: the slot holds a row of the table of the index, and the arrays have room for every column that
        // an index can have. The memory of the last row is freed before this one is read.
        guard(|| unsafe {
            let Some(estate) = estate else {
                for ((attno, to), null) in key.attnos().zip(to).zip(to_null) {
                    *to = pg::slot_getattr(slot, i32::from(attno), null);
                }
                return;
            };
            let context = pg::MakePerTupleExprContext(estate.as_ptr());
            pg::MemoryContextReset((*context).ecxt_per_tuple_memory);
            (*context).ecxt_scantuple = slot;
            pg::FormIndexDatum(info.as_ptr(), slot, estate.as_ptr(), to.as_mut_ptr(), to_null.as_mut_ptr());
        })?;
        // SAFETY: the values were read for this key, and they live until the next row is read.
        read(unsafe { key.values(values.as_ptr(), nulls.as_ptr()) })
    }

    /// Gives `put` the fingerprint of the key of each row, until it has no room. Tells whether there was room.
    pub(super) fn fold(
        &self,
        tids: impl IntoIterator<Item = CItemPointerData>,
        put: &mut dyn FnMut(u64) -> Result<bool, SiftError>,
    ) -> Result<bool, SiftError> {
        let mut fetch = TableFetch::new(self.table)?;
        for tid in tids {
            if let Some(row) = fetch.next(&mut Versions::new(tid), Seen::All)? {
                let print = self.with_key(&row, |key| key.fingerprint())?;
                if print != 0 && !put(print)? {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// Whether this transaction still sees a row at the address.
    pub(super) fn is_live(&self, tid: CItemPointerData) -> Result<bool, SiftError> {
        Ok(TableFetch::new(self.table)?.next(&mut Versions::new(tid), Seen::Own)?.is_some())
    }

    /// Whether other transactions write to the table while the index is built.
    pub(super) fn builds_concurrently(&self) -> bool {
        // SAFETY: the info lives as long as the reader.
        unsafe { (*self.reader.info.as_ptr()).ii_Concurrent }
    }
}

/// The rows of a plan with one key. Drop ends the scan.
pub(super) struct UniqueKeyScan<'a> {
    scan: NonNull<IndexScanDescData>,
    slot: SlotRow<'a>,
    borrow: PhantomData<&'a DirtySnapshot>,
}

impl<'a> UniqueKeyScan<'a> {
    pub(super) fn new(
        rows: &KeyRows<'a>,
        plan: UniquePlan<'a>,
        keys: &'a UniqueScanKeys<'_>,
        dirty: &'a DirtySnapshot,
    ) -> Result<Self, SiftError> {
        let slot = SlotRow::new(rows.table)?;
        let (table, index) = (rows.table.as_ptr().cast(), rows.index.as_ptr().cast());
        let count = keys.len() as i32;
        // SAFETY: the relations are open, and the snapshot, the keys and the plan live as long as the scan.
        let scan = guard(|| unsafe {
            let scan = version::begin_index_scan(table, index, Seen::Dirty(dirty).snapshot(), count);
            pg::index_rescan(scan, keys.as_ptr().cast_mut(), count, ptr::null_mut(), 0);
            (crate::host::bindings().agg.sift_f2_scan_set_plan)(scan.cast(), plan.as_ptr());
            scan
        })?;
        NonNull::new(scan).map_or_else(|| no("index scan"), |scan| Ok(Self { scan, slot, borrow: PhantomData }))
    }

    pub(super) fn next(&mut self) -> Result<Option<IndexedRow<'_>>, SiftError> {
        let (scan, slot) = (self.scan.as_ptr(), self.slot.slot.as_ptr());
        // SAFETY: the scan is open, and the slot belongs to its table.
        let found = guard(|| unsafe { pg::index_getnext_slot(scan, ScanDirection::ForwardScanDirection, slot) })?;
        Ok(found.then(|| self.slot.row()))
    }
}

impl Drop for UniqueKeyScan<'_> {
    fn drop(&mut self) {
        let scan = self.scan.as_ptr();
        // SAFETY: this value owns the scan.
        keep(guard(|| unsafe { pg::index_endscan(scan) }));
    }
}
