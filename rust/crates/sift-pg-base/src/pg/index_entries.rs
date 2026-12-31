//! The entries of the btree indexes of a table, compared with its rows.

use core::ptr::null_mut;
use sift_abi::{HostRel, HostSnap};
use sift_pg_sys::pg::{self, InterruptPending, ItemPointerData, Relation, ScanDirection};

use super::borrow::PgOidList;
use super::{LockMode, OpenRel, PgError, guard};

/// Entries of an index that lead to a row with another key, or to no row on a page that says that every row is visible.
#[derive(Clone, Copy, Debug, Default)]
pub struct StrayEntries {
    pub count: u64,
    /// The block and the offset of one of them.
    pub first: (u32, u16),
}

const fn place(row: ItemPointerData) -> (u32, u16) {
    ((row.ip_blkid.bi_hi as u32) << 16 | row.ip_blkid.bi_lo as u32, row.ip_posid)
}

/// Opens the indexes of a table.
pub fn indexes_of(table: &HostRel) -> Result<Vec<OpenRel>, PgError> {
    // SAFETY: a `&HostRel` is an open relation; the list belongs to the current memory context.
    let list = guard(|| unsafe { PgOidList::from_raw(pg::RelationGetIndexList(table.as_ptr().cast())) })?;
    list.iter().map(|index| OpenRel::index(index, LockMode::ACCESS_SHARE)).collect()
}

/// Finds the entries of deleted rows: a query through the index would return a row that is gone or a wrong one.
/// Only a btree that queries can use is read.
///
/// The scan keeps its page of the index pinned, so that no VACUUM removes a row whose entry was just read.
pub fn stray_entries(table: &HostRel, index: &HostRel, snapshot: &HostSnap) -> Result<StrayEntries, PgError> {
    const COLUMNS: usize = pg::INDEX_MAX_KEYS as usize;
    let mut stray = StrayEntries::default();
    let (table, index): (Relation, Relation) = (table.as_ptr().cast(), index.as_ptr().cast());
    let snapshot = snapshot.as_ptr().cast();
    // SAFETY: both relations stay open and the snapshot registered; a raised error gives up what the body opened. No
    // index has more columns than the arrays, and the slot holds a row when its values are read.
    guard(|| unsafe {
        if (*(*index).rd_rel).relam != pg::BTREE_AM_OID || !(*(*index).rd_index).indisvalid {
            return;
        }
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
            let visible = i32::from(pg::visibilitymap_get_status(table, place(row).0, &raw mut map));
            let (mut at, mut again, mut found) = (row, true, false);
            while again && !found {
                again = false;
                found = pg::table_index_fetch_tuple(fetch, &raw mut at, snapshot, slot, &raw mut again, null_mut());
            }
            if if found { !same_values() } else { visible & pg::VISIBILITYMAP_ALL_VISIBLE != 0 } {
                stray = StrayEntries { count: stray.count + 1, first: place(row) };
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
