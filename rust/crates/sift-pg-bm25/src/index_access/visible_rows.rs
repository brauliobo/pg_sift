use crate::bm25::{sift_vis_begin, sift_vis_end, sift_vis_fetch};
use crate::index_access::document::Document;
use crate::index_access::key_values::RowKeys;
use crate::index_access::{pack_tid, unpack_tid};
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::abi::engine::CSiftVis;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{McxtOps, McxtRef, PgError, RelFields, guard};
use sift_pg_base::sys::pg::{self, BlockIdData, ItemPointerData, TupleTableSlot};

/// Reads the rows of a table that the active snapshot sees, and their documents in one of its indexes.
pub(crate) struct VisibleRows<'a> {
    visibility: PgRef<'a, CSiftVis>,
    slot: PgRef<'a, TupleTableSlot>,
    keys: Option<RowKeys<'a>>,
}

/// The version of the directory of an index that a search read, which tells what its rows can skip.
#[derive(Clone, Copy)]
pub(crate) struct ReadDirectory<'a> {
    pub index: &'a HostRel,
    pub version: u32,
}

pub(crate) fn item_pointer(key: u64) -> ItemPointerData {
    let (block, offset) = unpack_tid(key);
    ItemPointerData { ip_blkid: BlockIdData { bi_hi: (block >> 16) as u16, bi_lo: block as u16 }, ip_posid: offset }
}

pub(crate) fn item_key(tid: ItemPointerData) -> u64 {
    let block = u32::from(tid.ip_blkid.bi_hi) << 16 | u32::from(tid.ip_blkid.bi_lo);
    pack_tid(block, tid.ip_posid)
}

impl<'a> VisibleRows<'a> {
    /// The indexes must be on `table`, and a snapshot must be active.
    pub(crate) fn open(
        table: &'a HostRel,
        documents_of: Option<&'a HostRel>,
        directory: Option<ReadDirectory<'a>>,
        cx: McxtRef<'a>,
    ) -> Result<Self, PgError> {
        let indexes = [documents_of, directory.map(|read| read.index)];
        if indexes.iter().flatten().any(|index| index.indexed_table() != Some(table.oid())) {
            return Err(SiftError::invariant("sift: rows are read through an index of another table").into());
        }
        // SAFETY: reads the state of this backend.
        if !pg::ActiveSnapshotSet() {
            return Err(SiftError::invariant("sift: rows are read without a snapshot").into());
        }
        let visibility = unsafe { PgRef::from_raw(cx.zeroed::<CSiftVis>()?.leak()) }
            .ok_or_else(|| SiftError::invariant("missing visibility state"))?;
        let (index, version) = directory.map_or((core::ptr::null_mut(), 0), |read| (read.index.as_ptr(), read.version));
        // SAFETY: the relations are open, a snapshot is active, and the parts are made in `cx`.
        let slot = cx.switch(|| {
            guard(|| unsafe {
                sift_vis_begin(visibility.as_ptr(), table.as_ptr(), pg::GetActiveSnapshot().cast(), index, version);
                pg::table_slot_create(table.as_ptr().cast(), core::ptr::null_mut())
            })
        })?;
        // SAFETY: the index is open, and the slot is one of its table.
        let slot = unsafe { PgRef::from_raw(slot) }.ok_or_else(|| SiftError::invariant("missing table slot"))?;
        let keys = documents_of.map(|index| unsafe { RowKeys::open(index, slot, cx) }).transpose()?;
        Ok(Self { visibility, slot, keys })
    }

    pub(crate) fn visibility(&mut self) -> &mut CSiftVis {
        unsafe { &mut *self.visibility.as_ptr() }
    }

    /// Reads the version that the snapshot sees of the row at `key`, and returns where it is.
    pub(crate) fn fetch(&mut self, key: u64) -> Result<Option<u64>, PgError> {
        let (visibility, slot) = (self.visibility.as_ptr(), self.slot.as_ptr());
        let mut tid = item_pointer(key);
        // SAFETY: the visibility and the slot belong to the table, and no document of the last row is borrowed.
        let found = guard(|| unsafe { sift_vis_fetch(visibility, (&raw mut tid).cast(), slot.cast()) })?;
        Ok(found.then(|| item_key(tid)))
    }

    /// The document of the row at `key`, or `None` when the snapshot sees no row or it has no document.
    pub(crate) fn document(&mut self, key: u64) -> Result<Option<Document<'_>>, PgError> {
        if self.fetch(key)?.is_none() { Ok(None) } else { self.fetched_document() }
    }

    /// The document of the row that the last `fetch` found.
    fn fetched_document(&mut self) -> Result<Option<Document<'_>>, PgError> {
        let Some(keys) = &mut self.keys else {
            return Ok(None);
        };
        // SAFETY: the slot keeps the row until the next `fetch`, which needs this value for itself.
        guard(|| unsafe { keys.form() })?;
        keys.document()
    }

    pub(crate) fn close(self) -> Result<(), PgError> {
        let (visibility, slot) = (self.visibility.as_ptr(), self.slot.as_ptr());
        self.keys.map(RowKeys::close).transpose()?;
        // SAFETY: nothing uses the parts any more.
        guard(|| unsafe {
            sift_vis_end(visibility);
            pg::ExecDropSingleTupleTableSlot(slot);
        })
    }
}
