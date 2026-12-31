//! The rows of the table behind a projection: read by address, tested, and kept for the answer.

use core::ptr;
use sift_abi::{HostMemCtx, HostSlot, PgCustomScanState};
use sift_f2_agg::proj::{SIFT_PROJ_VET_CACHE_SZ, vet_cache_idx};
use sift_host::SiftError;
use sift_pg_base::pg::executor::Slot;
use sift_pg_base::pg::{McxtOps, McxtRef, PgError, guard};
use sift_pg_f2_storage::manifest::core_ext_vis::{CSiftVisF2Guard, sift_rs_vis_f2_current};
use sift_pg_sys::pg::{
    self, BlockIdData, Buffer, CustomScanState, IndexFetchTableData, ItemPointerData, MinimalTuple, RelationData,
    SnapshotData, TupleTableSlot,
};

const NO_PAGE: Buffer = 0;

/// Reads rows of a table by address. It is valid until [`end`](Self::end), or until the query fails.
#[derive(Debug)]
pub(crate) struct HeapRows {
    node: *mut CustomScanState,
    table: *mut RelationData,
    snapshot: *mut SnapshotData,
    memory: *mut HostMemCtx,
    /// The projection belongs to an index, so its rows can be dead in the table.
    by_index: bool,
    fetch: *mut IndexFetchTableData,
    slot: *mut TupleTableSlot,
    kept_slot: *mut TupleTableSlot,
    kept: [Option<(u64, MinimalTuple)>; SIFT_PROJ_VET_CACHE_SZ],
    map_page: Buffer,
}

impl HeapRows {
    /// # Safety
    /// The node must scan a table, and `memory` must live until `end`.
    pub(crate) unsafe fn begin(node: &PgCustomScanState, memory: McxtRef<'_>, by_index: bool) -> Result<Self, PgError> {
        let (table, snapshot) = (super::node::table_of(node)?, super::node::snapshot_of(node)?);
        // SAFETY: the node holds the table open, and the guard catches an error.
        let (fetch, slot, kept_slot) = memory.switch(|| {
            guard(|| unsafe {
                let slot = pg::table_slot_create(table, ptr::null_mut());
                let kept_slot =
                    pg::MakeSingleTupleTableSlot((*slot).tts_tupleDescriptor, &raw const pg::TTSOpsMinimalTuple);
                (pg::table_index_fetch_begin(table), slot, kept_slot)
            })
        })?;
        let (node, memory, kept) = (node.as_ptr().cast(), memory.as_ptr(), [None; SIFT_PROJ_VET_CACHE_SZ]);
        Ok(Self { node, table, snapshot, memory, by_index, fetch, slot, kept_slot, kept, map_page: NO_PAGE })
    }

    pub(crate) fn end(self) -> Result<(), PgError> {
        // SAFETY: `begin` made these, and nothing uses them any more.
        guard(|| unsafe {
            if self.map_page != NO_PAGE {
                pg::ReleaseBuffer(self.map_page);
            }
            pg::table_index_fetch_end(self.fetch);
            pg::ExecDropSingleTupleTableSlot(self.kept_slot);
            pg::ExecDropSingleTupleTableSlot(self.slot);
        })
    }

    /// The slot for a row of the table.
    pub(crate) fn slot(&self) -> &HostSlot {
        // SAFETY: `begin` made the slot, and it lives as long as this value.
        unsafe { &*self.slot.cast() }
    }

    /// # Safety
    /// Call it in a guard, with a live slot of this table.
    unsafe fn fetch(&self, addr: u64, slot: *mut TupleTableSlot) -> bool {
        // SAFETY: the caller upholds it.
        unsafe {
            let ip_blkid = BlockIdData { bi_hi: (addr >> 32) as u16, bi_lo: (addr >> 16) as u16 };
            let mut tid = ItemPointerData { ip_blkid, ip_posid: addr as u16 };
            pg::table_index_fetch_tuple(self.fetch, &mut tid, self.snapshot, slot, &mut false, &mut false)
        }
    }

    /// Whether the row in the slot passes the filter of the plan.
    ///
    /// # Safety
    /// Call it in a guard, when the slot holds a row.
    pub(crate) unsafe fn passes(&self) -> bool {
        // SAFETY: the node is live as long as this value, and the caller upholds the rest.
        unsafe {
            let scan = &(*self.node).ss;
            let (row, context) = (scan.ss_ScanTupleSlot, scan.ps.ps_ExprContext);
            let same_kind = (*row).tts_ops == (*self.slot).tts_ops;
            (*context).ecxt_scantuple = if same_kind { self.slot } else { pg::ExecCopySlot(row, self.slot) };
            let passes = pg::ExecQual(scan.ps.qual, context);
            pg::MemoryContextReset((*context).ecxt_per_tuple_memory);
            passes
        }
    }

    /// Whether the scan sees the row at `addr` and, with `filter`, the row passes the filter of the plan.
    /// A row that had to be read is kept for [`take`](Self::take).
    pub(crate) fn accepts(
        &mut self,
        part: Option<&mut CSiftVisF2Guard>,
        addr: u64,
        filter: bool,
    ) -> Result<bool, SiftError> {
        if !filter && self.by_index && self.is_current(part, addr)? {
            return Ok(true);
        }
        let place = vet_cache_idx(addr);
        let old = self.kept[place];
        // SAFETY: the context lives until `end`.
        let memory = unsafe { McxtRef::from_raw(self.memory) };
        // SAFETY: the kept rows are owned here, and the guard catches an error.
        let row = memory.switch(|| {
            guard(|| unsafe {
                if !self.fetch(addr, self.slot) || (filter && !self.passes()) {
                    return None;
                }
                if let Some((_, old)) = old {
                    pg::pfree(old.cast());
                }
                Some((addr, pg::ExecCopySlotMinimalTuple(self.slot)))
            })
        })?;
        if row.is_some() {
            self.kept[place] = row;
        }
        Ok(row.is_some())
    }

    /// Whether every snapshot sees the row at `addr`, and its part is still what the scan read.
    pub(crate) fn is_current(&mut self, part: Option<&mut CSiftVisF2Guard>, addr: u64) -> Result<bool, SiftError> {
        let Some(part) = part.filter(|part| !part.remapped && !part.moved) else {
            return Ok(false);
        };
        // SAFETY: the snapshot and the table outlive the scan, and the guard catches an error.
        let visible = guard(|| unsafe {
            (*self.snapshot).snapshot_type == pg::SnapshotType::SNAPSHOT_MVCC
                && i32::from(pg::visibilitymap_get_status(self.table, (addr >> 16) as u32, &mut self.map_page))
                    & pg::VISIBILITYMAP_ALL_VISIBLE
                    != 0
        })?;
        let mut current = false;
        if visible {
            sift_rs_vis_f2_current(part, &mut current)?;
        }
        Ok(current)
    }

    /// Moves the kept row at `addr` to `to`.
    pub(crate) fn take(&mut self, addr: u64, to: &HostSlot) -> Result<bool, PgError> {
        let Some((_, row)) = self.kept[vet_cache_idx(addr)].take_if(|(kept, _)| *kept == addr) else {
            return Ok(false);
        };
        // SAFETY: the slot takes over the row and frees it when it is cleared.
        let kept: &HostSlot = unsafe { &*guard(|| pg::ExecStoreMinimalTuple(row, self.kept_slot, true))?.cast() };
        to.copy_from(kept)?;
        kept.clear()?;
        Ok(true)
    }

    /// Reads the row at `addr` into `to`, if the scan sees it.
    pub(crate) fn read(&mut self, addr: u64, to: &HostSlot) -> Result<bool, PgError> {
        let direct = to.same_kind(self.slot());
        let into = if direct { to } else { self.slot() };
        // SAFETY: the slot keeps rows as the table does, and the guard catches an error.
        let found = guard(|| unsafe { self.fetch(addr, into.as_ptr().cast()) })?;
        if found && !direct {
            to.copy_from(into)?;
        }
        Ok(found)
    }
}
