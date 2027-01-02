use crate::abi::sift_types::{CSiftCell, CSiftPartSpec};
use crate::f2::storage::abi::consts::{SIFT_H_ABORTED, SNAPSHOT_MVCC, XACT_ABORTED};
use crate::f2::storage::build::metadata_hooks::sift_f2d_pdel_idx_has;
use crate::f2::storage::granule::part::write_abi::{FROZEN_XID, xid_is_normal};
use crate::f2::storage::l0::del::pend::CPendDelIndex;
use crate::f2::storage::l0::ops::href_fetch::{SIFT_XSTAT_NOT_SEEN, blocks_of, sift_href_sort_dedup};
use crate::f2::storage::l0::ops::pg::calls::{has_snapshot, needs_snapshot, pop_snapshot, push_transaction_snapshot};
use crate::f2::storage::l0::uniq::{CItemPointerData, CL0HeapRef};
use crate::f2::storage::leaf::preaggregate::check_for_serializable_conflict_out_needed;
use crate::f2::storage::root::stor::{StorageAccess, StorageMetadata};
use crate::guard::call_host;
use crate::host::{CXidCache, CXidHorizonCache};
use crate::storage::root::rel::{
    prims::{IndexValues, rel_make_row},
    rel::sift_f2_rel,
};
use core::ptr;
use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_f2_l0::rows::{RowHead, RowKey, Rows};
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::pg::{OnRelation, RelFields as _, check_interrupts};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::common::CFullTransactionId;
use sift_pg_sys::pg;
use sift_pg_table::rows::HostRow;

/// The rows of a heap that an index refers to, one after the other; `BlHrefCur` in C.
#[repr(C)]
struct HeapCursor {
    _private: core::cell::UnsafeCell<[u8; 0]>,
}

sift_pg_base::pg_status! {
    fn sift_href_open(
        index: *mut HostRel,
        snap: *mut HostSnap,
        any: bool,
        want_att: *const bool,
        blks: *mut u32,
        nblks: u32,
        values: &mut *mut pg::Datum,
        isnull: &mut *mut bool,
        out: &mut *mut HeapCursor,
    );
    fn sift_href_close(cur: *mut HeapCursor);
    fn sift_href_fetch(
        cur: *mut HeapCursor,
        tid: *const CItemPointerData,
        frozen: &mut bool,
        cmin: &mut u32,
        out: &mut bool,
    );
    fn sift_href_fetch_own(cur: *mut HeapCursor, tid: *const CItemPointerData, out: &mut bool);
    fn sift_href_project(cur: *mut HeapCursor);
    fn sift_href_reset(cur: *mut HeapCursor);
}

/// Which rows a cursor finds.
#[derive(Copy, Clone)]
enum Visible<'a> {
    /// Those of the running transaction.
    Own,
    /// Those the snapshot sees, or without one all that are not aborted.
    To(Option<&'a HostSnap>),
}

/// A row that a cursor is at.
struct HeapRow {
    is_frozen: bool,
    /// The command that wrote it, when the running transaction did.
    cmin: u32,
}

/// Rows of the heap on their way to a buffer: the one projected last, and what it takes to project them.
struct HeapRowProjector<'a> {
    index: &'a HostRel,
    cur: *mut HeapCursor,
    /// The blocks the cursor reads, which it points into.
    _blocks: Vec<u32>,
    values: *mut pg::Datum,
    isnull: *mut bool,
    f: *const crate::f2::storage::abi::structs::CSiftF2Rel,
    rowcxt: *mut sift_abi::HostMemCtx,
    cells: Vec<CSiftCell>,
    elem: Vec<*mut CSiftCell>,
    key: RowKey,
}

impl Drop for HeapRowProjector<'_> {
    fn drop(&mut self) {
        // SAFETY: the cursor is open until here.
        let _ = call_host(|err| unsafe { sift_href_close(self.cur, err) });
    }
}

impl HeapRowProjector<'_> {
    /// Goes to the row at `tid`, or returns `None` when it is not to be seen.
    fn fetch(&mut self, tid: &CItemPointerData) -> Result<Option<HeapRow>, SiftError> {
        let mut row = HeapRow { is_frozen: false, cmin: 0 };
        // SAFETY: the cursor is open.
        let mut found = false;
        call_host(|err| unsafe { sift_href_fetch(self.cur, tid, &mut row.is_frozen, &mut row.cmin, &mut found, err) })?;
        Ok(found.then_some(row))
    }

    /// Goes to the row at `tid`, and says whether the running transaction wrote it.
    fn fetch_own(&mut self, tid: &CItemPointerData) -> Result<bool, SiftError> {
        // SAFETY: the cursor is open.
        let mut own = false;
        call_host(|err| unsafe { sift_href_fetch_own(self.cur, tid, &mut own, err) })?;
        Ok(own)
    }

    /// Projects the row at `tid`, which was fetched last, and hands it to `take`. `staged` rows have a key already.
    unsafe fn project(
        &mut self,
        tid: &CItemPointerData,
        staged: bool,
        take: impl FnOnce(&Self) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        unsafe {
            call_host(|err| sift_href_project(self.cur, err))?;
            if (*self.f).has_groups {
                self.elem.fill(ptr::null_mut());
            }
            if !staged {
                self.key = [0; size_of::<RowKey>()];
            }
            let n = self.index.column_count();
            let row = IndexValues {
                values: crate::guard::opt_slice(self.values.cast(), n),
                isnull: crate::guard::opt_slice(self.isnull, n),
            };
            rel_make_row(
                self.index,
                &*self.f,
                self.rowcxt.as_ref(),
                &*ptr::from_ref(tid).cast(),
                row,
                &mut self.cells,
                crate::guard::opt_slice_mut(self.elem.as_mut_ptr().cast(), self.elem.len()),
                (!staged).then_some(&mut self.key),
                staged,
            )
            .on_relation(self.index)?;
            let taken = take(self);
            crate::f2::storage::build::du::reset_mcxt(self.rowcxt);
            call_host(|err| sift_href_reset(self.cur, err))?;
            taken
        }
    }
}

/// The columns of the index that `cols`, columns of its parts, are read from, or `None` when that is all.
fn wanted_columns(index: &HostRel, cols: &[bool]) -> Result<Option<[bool; pg::INDEX_MAX_KEYS as usize]>, SiftError> {
    let mut want = [false; pg::INDEX_MAX_KEYS as usize];
    let natts = index.index().map_or(0, |index| index.columns as usize);
    let schema = crate::f2::storage::root::stor::compact_prune::schema_of(index)?;
    for (at, _) in cols.iter().enumerate().filter(|(_, wanted)| **wanted) {
        let attno = schema.cols()[at].attno as usize;
        if (1..=natts).contains(&attno) {
            want[attno - 1] = true;
        }
    }
    Ok(want[..natts].contains(&false).then_some(want))
}

/// Opens a cursor for `blocks`, or without any for rows anywhere.
unsafe fn open_cursor<'a>(
    index: &'a HostRel,
    visible: Visible<'_>,
    cols: Option<&[bool]>,
    mut blocks: Vec<u32>,
) -> Result<HeapRowProjector<'a>, SiftError> {
    unsafe {
        let f = sift_f2_rel(index.as_ptr());
        let mut rc = StorageAccess { kind: 11, mode: 0, relation: index.as_ptr().cast(), ..Default::default() };
        rc.open_result()?;
        let rowcxt = rc.result;
        let ncols = (*f).ncols();
        let want = cols.map(|cols| wanted_columns(index, &cols[..ncols.min(cols.len())])).transpose()?.flatten();
        let want = want.as_ref().map_or(ptr::null(), |want| want.as_ptr());
        let (snap, any) = match visible {
            Visible::Own => (ptr::null_mut(), true),
            Visible::To(snap) => (snap.map_or(ptr::null_mut(), HostSnap::as_ptr), false),
        };
        let nblks = blocks.len() as u32;
        let blks = if blocks.is_empty() { ptr::null_mut() } else { blocks.as_mut_ptr() };
        let (mut values, mut isnull) = (ptr::null_mut(), ptr::null_mut());
        let mut cur = ptr::null_mut();
        call_host(|err| {
            sift_href_open(index.as_ptr(), snap, any, want, blks, nblks, &mut values, &mut isnull, &mut cur, err)
        })?;
        Ok(HeapRowProjector {
            index,
            cur,
            _blocks: blocks,
            values,
            isnull,
            f,
            rowcxt: rowcxt.cast(),
            cells: vec![CSiftCell::default(); ncols.max(1)],
            elem: vec![ptr::null_mut(); ncols.max(1)],
            key: [0; size_of::<RowKey>()],
        })
    }
}

/// Runs `read` with an active snapshot, that of the transaction if `push`.
fn with_snapshot<T>(push: bool, read: impl FnOnce() -> Result<T, SiftError>) -> Result<T, SiftError> {
    if !push {
        return read();
    }
    push_transaction_snapshot()?;
    let done = read();
    pop_snapshot()?;
    done
}

/// Appends the rows that references stand for, until `rows` takes `budget` bytes, and returns the
/// first reference left. Rows that are gone from the heap are passed over.
pub unsafe fn stage_values(
    index: &HostRel,
    spec: &CSiftPartSpec,
    refs: &Rows,
    budget: usize,
    rows: &mut Rows,
) -> Result<usize, SiftError> {
    with_snapshot(!has_snapshot(), || {
        // SAFETY: the caller has the index open, and `spec` is that of its parts.
        let mut heap = unsafe { open_cursor(index, Visible::Own, None, Vec::new())? };
        for next in 0..refs.len() {
            if rows.mem_bytes() >= budget {
                return Ok(next);
            }
            check_interrupts()?;
            let tid = CItemPointerData::from_u64(refs.tids()[next]);
            if heap.fetch_own(&tid)? {
                let (xmin, cmin, subxid) = (refs.xmins()[next], refs.cmins()[next], refs.subxids()[next]);
                let head = RowHead { tid: refs.tids()[next], xmin, cmin, subxid };
                // SAFETY: the row was just fetched, and has a cell for each column of `spec`.
                unsafe {
                    heap.project(&tid, true, |heap| {
                        let row = HostRow::new(spec, heap.cells.as_ptr(), heap.elem.as_ptr().cast());
                        rows.push(head, refs.keys()[next], &row)
                    })?;
                }
            }
        }
        Ok(refs.len())
    })
}
/// Appends the rows that `refs` stand for, those `snap` can see or, without one, all that are not aborted, except the
/// deleted ones of `deleted`. `cols` says which columns are read. Returns whether rows of an earlier flush are gone.
///
/// # Safety
/// `index` must be open and `spec` that of its parts, which has as many columns as `cols`.
pub unsafe fn href_rows(
    index: &HostRel,
    spec: &CSiftPartSpec,
    snap: Option<&HostSnap>,
    deleted: Option<&CPendDelIndex>,
    refs: &mut [CL0HeapRef],
    cols: Option<&[bool]>,
    mut rows: Option<&mut Rows>,
) -> Result<(bool, u64), SiftError> {
    // SAFETY: the caller promises it; the cursor stays open until the last row is projected.
    unsafe {
        let refs = visible_refs(index, snap, deleted, refs)?;
        let gone = snap.is_none() && deleted.is_some();
        if refs.is_empty() {
            return Ok((gone, 0));
        }
        let blocks = blocks_of(refs);
        let found = with_snapshot(needs_snapshot(), || {
            let mut heap = open_cursor(index, Visible::To(snap), cols, blocks)?;
            let mut found = 0;
            for href in &*refs {
                let Some(row) = heap.fetch(&href.ctid)? else {
                    continue;
                };
                if let Some(rows) = rows.as_deref_mut() {
                    let own = StorageMetadata::run_oid(5, 0, href.xmin).mode != 0;
                    let xmin = if row.is_frozen { FROZEN_XID } else { href.xmin };
                    let head =
                        RowHead { tid: href.ctid.to_u64(), xmin, cmin: if own { row.cmin } else { 0 }, subxid: 0 };
                    heap.project(&href.ctid, false, |heap| {
                        rows.push(head, heap.key, &HostRow::new(spec, heap.cells.as_ptr(), heap.elem.as_ptr().cast()))
                    })?;
                }
                found += 1;
            }
            Ok(found)
        })?;
        Ok((gone || snap.is_none() && found < refs.len(), found as u64))
    }
}

/// The references whose rows are to be fetched, in the order of the heap and one for each address. A serializable
/// snapshot also has the rows it does not see fetched: the heap records the conflict with their writer.
unsafe fn visible_refs<'a>(
    index: &HostRel,
    snap: Option<&HostSnap>,
    deleted: Option<&CPendDelIndex>,
    refs: &'a mut [CL0HeapRef],
) -> Result<&'a mut [CL0HeapRef], SiftError> {
    // SAFETY: the caller of `href_rows` promises live arguments, and each cache is set up before it is asked.
    unsafe {
        let mvcc = snap.filter(|snap| {
            let mut kind = StorageMetadata { kind: 4, mode: 0, relation: snap.as_ptr().cast(), ..Default::default() };
            kind.inspect();
            kind.mode == SNAPSHOT_MVCC
        });
        let mut conflicts = false;
        if let Some(snap) = mvcc {
            let relation = ptr::from_ref(index).cast_mut();
            host_result!(check_for_serializable_conflict_out_needed(relation, snap.as_ptr(), &mut conflicts))?;
        }
        let (mut seen, mut horizon) = (CXidCache::new_zeroed(), CXidHorizonCache::new_zeroed());
        if let Some(snap) = mvcc {
            (crate::host::bindings().crt.sift_xid_cache_init)(&mut seen, snap.as_ptr());
        } else {
            (crate::host::bindings().crt.sift_xid_horizon_init)(&mut horizon, CFullTransactionId { value: 0 });
        }
        let mut is_there = |xid| {
            if mvcc.is_some() {
                match (crate::host::bindings().crt.sift_xid_cache_status)(&mut seen, xid) {
                    XACT_ABORTED => false,
                    SIFT_XSTAT_NOT_SEEN => conflicts,
                    _ => true,
                }
            } else {
                (crate::host::bindings().crt.sift_xid_horizon_status)(&mut horizon, xid) != SIFT_H_ABORTED
            }
        };
        let mut count = 0;
        for at in 0..refs.len() {
            let href = refs[at];
            let there = !xid_is_normal(href.xmin) || is_there(href.xmin);
            if there && deleted.is_none_or(|px| !sift_f2d_pdel_idx_has(ptr::from_ref(px).cast(), href.ctid.to_u64())) {
                refs[count] = href;
                count += 1;
            }
        }
        let count = sift_href_sort_dedup(&mut refs[..count]) as usize;
        Ok(&mut refs[..count])
    }
}
