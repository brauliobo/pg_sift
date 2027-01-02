//! The entries of the btree indexes of a table and its rows, compared with each other.

use super::build_scan::COLUMNS;
use core::ops::ControlFlow;
use core::ptr::null_mut;
use sift_abi::{HostRel, HostSnap};
use sift_pg_sys::pg::{self, InterruptPending, ItemPointerData, Relation, ScanDirection};

use super::borrow::PgOidList;
use super::{IndexRel, LockMode, OpenRel, PgError, TableRows, guard};

/// Rows or entries of an index with the same fault.
#[derive(Clone, Copy, Debug, Default)]
pub struct Faults {
    pub count: u64,
    /// The address of one of them: the block above 16 bits of the offset.
    pub example: u64,
}

impl Faults {
    pub const fn add(&mut self, address: u64) {
        *self = Self { count: self.count + 1, example: address };
    }
}

const fn address(row: ItemPointerData) -> u64 {
    (row.ip_blkid.bi_hi as u64) << 32 | (row.ip_blkid.bi_lo as u64) << 16 | row.ip_posid as u64
}

/// Opens the btree indexes of a table that queries can use.
pub fn btrees_of(table: &HostRel) -> Result<Vec<OpenRel<IndexRel>>, PgError> {
    // SAFETY: a `&HostRel` is an open relation; the list belongs to the current memory context.
    let list = guard(|| unsafe { PgOidList::from_raw(pg::RelationGetIndexList(table.as_ptr().cast())) })?;
    let mut indexes = list
        .iter()
        .map(|index| OpenRel::<IndexRel>::open(index, LockMode::ACCESS_SHARE))
        .collect::<Result<Vec<_>, _>>()?;
    indexes.retain(|index| {
        let index: Relation = index.as_ptr().cast();
        // SAFETY: the index is open.
        unsafe { (*(*index).rd_rel).relam == pg::BTREE_AM_OID && (*(*index).rd_index).indisvalid }
    });
    Ok(indexes)
}

/// Calls `each` with the address of every visible row that `index` must have an entry for.
pub fn indexed_rows(
    table: &HostRel,
    index: &HostRel,
    snapshot: &HostSnap,
    mut each: impl FnMut(u64),
) -> Result<(), PgError> {
    // SAFETY: the table and the index stay open and the snapshot registered. The state belongs to the current memory
    // context until it is freed after the scan. The row is in its slot while the predicate reads it, and the closure of
    // the scan owns nothing.
    unsafe {
        let (executor, context, predicate) = guard(|| {
            let (info, executor) = (pg::BuildIndexInfo(index.as_ptr().cast()), pg::CreateExecutorState());
            let predicate = pg::ExecPrepareQual((*info).ii_Predicate, executor);
            (executor, pg::MakePerTupleExprContext(executor), predicate)
        })?;
        TableRows::new(table.as_ptr().cast(), snapshot.as_ptr().cast()).scan(None, |_, row| {
            row.read_by(&mut *context);
            if pg::ExecQual(predicate, context) {
                each(row.tid());
            }
            pg::ReScanExprContext(context);
            ControlFlow::Continue(())
        })?;
        guard(|| pg::FreeExecutorState(executor))
    }
}

/// Finds the entries of deleted rows: they lead to a row with another key, or to no row on a page that says that every
/// row is visible, so a query through the btree would return a wrong row or one that is gone. Calls `sound` with the
/// address of the row that any other entry leads to.
///
/// The scan keeps its page of the index pinned, so that no VACUUM removes a row whose entry was just read.
pub fn stray_entries(
    table: &HostRel,
    index: &HostRel,
    snapshot: &HostSnap,
    mut sound: impl FnMut(u64),
) -> Result<Faults, PgError> {
    let mut stray = Faults::default();
    let (table, index): (Relation, Relation) = (table.as_ptr().cast(), index.as_ptr().cast());
    let snapshot = snapshot.as_ptr().cast();
    // SAFETY: both relations stay open and the snapshot registered; a raised error gives up what the body opened. No
    // index has more columns than the arrays, and the slot holds a row when its values are read.
    guard(|| unsafe {
        let (mut map, slot) = (0, pg::table_slot_create(table, null_mut()));
        let (info, executor) = (pg::BuildIndexInfo(index), pg::CreateExecutorState());
        let context = pg::MakePerTupleExprContext(executor);
        (*context).ecxt_scantuple = slot;
        let fetch = pg::table_index_fetch_begin(table);
        #[cfg(feature = "pg17")]
        let scan = pg::index_beginscan(table, index, snapshot, 0, 0);
        #[cfg(not(any(feature = "pg17", feature = "pg19")))]
        let scan = pg::index_beginscan(table, index, snapshot, null_mut(), 0, 0);
        #[cfg(feature = "pg19")]
        let scan = pg::index_beginscan(table, index, snapshot, null_mut(), 0, 0, 0);
        (*scan).xs_want_itup = true;
        pg::index_rescan(scan, null_mut(), 0, null_mut(), 0);
        let columns = (*index).rd_att;
        let same_values = || {
            let (mut row, mut row_null) = ([0; COLUMNS], [false; COLUMNS]);
            let (mut entry, mut entry_null) = ([0; COLUMNS], [false; COLUMNS]);
            pg::ReScanExprContext(context);
            pg::FormIndexDatum(info, slot, executor, row.as_mut_ptr(), row_null.as_mut_ptr());
            let formed = pg::index_form_tuple(columns, row.as_ptr(), row_null.as_ptr());
            pg::index_deform_tuple(formed, columns, row.as_mut_ptr(), row_null.as_mut_ptr());
            pg::index_deform_tuple((*scan).xs_itup, columns, entry.as_mut_ptr(), entry_null.as_mut_ptr());
            let same = (0..(*columns).natts as usize).all(|at| {
                let column = pg::TupleDescAttr(columns, at);
                row_null[at] == entry_null[at]
                    && (row_null[at]
                        || pg::datum_image_eq(row[at], entry[at], (*column).attbyval, (*column).attlen.into()))
            });
            pg::pfree(formed.cast());
            same
        };
        while let Some(&row) = pg::index_getnext_tid(scan, ScanDirection::ForwardScanDirection).as_ref() {
            if (&raw const InterruptPending).read_volatile() != 0 {
                pg::ProcessInterrupts();
            }
            let visible = i32::from(pg::visibilitymap_get_status(table, (address(row) >> 16) as u32, &raw mut map));
            let (mut at, mut again, mut found) = (row, true, false);
            while again && !found {
                again = false;
                found = pg::table_index_fetch_tuple(fetch, &raw mut at, snapshot, slot, &raw mut again, null_mut());
            }
            match found {
                true if same_values() => sound(address((*slot).tts_tid)),
                false if visible & pg::VISIBILITYMAP_ALL_VISIBLE == 0 => {}
                _ => stray.add(address(row)),
            }
        }
        pg::index_endscan(scan);
        pg::FreeExecutorState(executor);
        pg::table_index_fetch_end(fetch);
        pg::ExecDropSingleTupleTableSlot(slot);
        if map != 0 {
            pg::ReleaseBuffer(map);
        }
    })?;
    Ok(stray)
}

/// Begins a zero-key index scan across PostgreSQL 17, 18, and 19.
pub fn index_beginscan_0(
    table: &mut pg::RelationData,
    index: &mut pg::RelationData,
    snapshot: pg::Snapshot,
) -> pg::IndexScanDesc {
    unsafe {
        #[cfg(feature = "pg17")]
        {
            pg::index_beginscan(table, index, snapshot, 0, 0)
        }
        #[cfg(not(any(feature = "pg17", feature = "pg19")))]
        {
            pg::index_beginscan(table, index, snapshot, null_mut(), 0, 0)
        }
        #[cfg(feature = "pg19")]
        {
            pg::index_beginscan(table, index, snapshot, null_mut(), 0, 0, 0)
        }
    }
}
