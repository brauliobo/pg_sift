//! The rows of a granule after the column deltas that a compaction folds into them.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_f2_l0::rows::{Cell, ColumnSource, Kind, RowHead, Rows};
use sift_host::SiftError;
use sift_pg_base::guard::{call_host, opt_slice};
use sift_pg_table::cd::fold_orch::sift_tbl_cd_fo_apply;
use sift_pg_table::rows::{FoldRows, cell_of, host_cell, kind_of, new_rows};

use crate::abi::sift_types::{CSiftCell, CSiftPartSpec};
use crate::f2::storage::abi::base::CExtent;
use crate::f2::storage::compact::runner::pg_leaves::sift_f2c_hyb_fold_granule;
use crate::f2::storage::l0::rowbuf::{
    CRowBuf, RowBufGuard, rowbuf_cell_impl, set_cell, sift_r3_rowbuf_add, sift_r3_rowbuf_new_named, sift_rowbuf_cell,
    sift_rowbuf_set_tid,
};

struct BufferColumns<'a> {
    from: &'a CRowBuf,
    spec: &'a CSiftPartSpec,
}

impl ColumnSource for BufferColumns<'_> {
    fn values(
        &mut self,
        col: usize,
        count: usize,
        put: &mut impl FnMut(&Cell<'_>) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        // SAFETY: the buffer holds `count` values of each column, made for this spec.
        let kind = kind_of(unsafe { *self.spec.kinds.add(col) });
        (0..count as c_int)
            .try_for_each(|at| put(&unsafe { cell_of(&sift_rowbuf_cell(self.from, col as c_int, at), kind) }))
    }
}

/// The rows of a granule: in the buffer they were read into until a group changes, then in `rows`.
#[derive(Debug)]
struct GranuleRows<'a> {
    buffer: RowBufGuard,
    spec: &'a CSiftPartSpec,
    rows: Option<Rows>,
}

impl GranuleRows<'_> {
    fn buffer(&self) -> &CRowBuf {
        // SAFETY: the guard owns a live buffer.
        unsafe { &*self.buffer.0 }
    }
}

impl FoldRows for GranuleRows<'_> {
    fn count(&self) -> usize {
        self.buffer().n as usize
    }
    fn kind(&self, col: usize) -> Kind {
        // SAFETY: the spec has a kind for each column of a patch.
        kind_of(unsafe { *self.spec.kinds.add(col) })
    }
    fn cell(&self, col: usize, row: usize) -> Cell<'_> {
        match &self.rows {
            Some(rows) => rows.cell(col, row),
            // SAFETY: the cell points into the buffer, which `self` keeps.
            None => unsafe { cell_of(&rowbuf_cell_impl(self.buffer(), col, row), self.kind(col)) },
        }
    }
    fn set(&mut self, col: usize, row: usize, cell: &Cell<'_>) -> Result<(), SiftError> {
        match &mut self.rows {
            Some(rows) => Ok(rows.set(col, row, cell)?),
            // SAFETY: the guard owns the buffer alone.
            None => set_cell(unsafe { &mut *self.buffer.0 }, row, col, &host_cell(*cell)),
        }
    }
    fn set_tid(&mut self, row: usize, tid: u64) {
        match &mut self.rows {
            Some(rows) => rows.set_tid(row, tid),
            // SAFETY: the guard owns the buffer alone.
            None => unsafe { sift_rowbuf_set_tid(self.buffer.0, row as c_int, tid) },
        }
    }
    fn grouped(&mut self) -> Result<&mut Rows, SiftError> {
        let rows = match self.rows.take() {
            Some(rows) => rows,
            // SAFETY: the buffer was made for this spec.
            None => unsafe { take_rows(self.buffer(), self.spec)? },
        };
        Ok(self.rows.insert(rows))
    }
}

/// Applies the column deltas of granule `granule` to `rows`, which begin at its row `row0`, and returns the buffer that
/// holds them now, made in the current memory context. The extents of replaced values go to `released`.
///
/// # Safety
/// `fold` must be open, and `rows` made for `spec` by its owner alone.
pub(crate) unsafe fn fold_rows(
    fold: *mut c_void,
    (part_gen, granule, row0): (u64, u32, u32),
    rows: *mut CRowBuf,
    spec: &CSiftPartSpec,
    released: (*mut *mut CExtent, *mut c_int),
) -> Result<*mut CRowBuf, SiftError> {
    // SAFETY: the caller promises it.
    unsafe {
        if fold.is_null() || (*rows).n == 0 || !sift_f2c_hyb_fold_granule(fold, part_gen, granule) {
            return Ok(rows);
        }
        let mut folded = GranuleRows { buffer: RowBufGuard(rows), spec, rows: None };
        sift_tbl_cd_fo_apply(fold.cast(), part_gen, granule, row0, &mut folded, released.0.cast(), released.1)?;
        match &folded.rows {
            Some(rows) => put_rows(rows, spec),
            None => Ok(core::mem::replace(&mut folded.buffer.0, ptr::null_mut())),
        }
    }
}

unsafe fn take_rows(from: &CRowBuf, spec: &CSiftPartSpec) -> Result<Rows, SiftError> {
    let len = from.n as usize;
    // SAFETY: the buffer holds these of each of its rows.
    let (tids, xmins, cmins) =
        unsafe { (opt_slice(from.tid, len), opt_slice(from.xmin, len), opt_slice(from.cmin, len)) };
    let heads = (0..len).map(|row| RowHead { tid: tids[row], xmin: xmins[row], cmin: cmins[row], subxid: 0 });
    let mut rows = new_rows(spec)?;
    rows.append(&heads.collect::<Vec<_>>(), &mut BufferColumns { from, spec })?;
    Ok(rows)
}

unsafe fn put_rows(rows: &Rows, spec: &CSiftPartSpec) -> Result<*mut CRowBuf, SiftError> {
    let layout = rows.layout();
    let mut to = RowBufGuard(ptr::null_mut());
    // SAFETY: the buffer is made here, and the cells point into `rows`.
    unsafe { call_host(|err| sift_r3_rowbuf_new_named(spec, c"sift f2 rowbuf".as_ptr(), &raw mut to.0, err))? };
    let mut elems: Vec<Vec<CSiftCell>> = vec![Vec::new(); layout.ncols()];
    for row in 0..rows.len() {
        let cells: Vec<CSiftCell> = (0..layout.ncols())
            .map(|col| if layout.parent(col).is_some() { CSiftCell::default() } else { host_cell(rows.cell(col, row)) })
            .collect();
        for (at, group) in layout.groups().iter().enumerate() {
            let starts = rows.starts(at);
            for &col in &group.members {
                elems[col].clear();
                elems[col].extend((starts[row]..starts[row + 1]).map(|j| host_cell(rows.cell(col, j as usize))));
            }
        }
        let elems: Vec<*const CSiftCell> = elems.iter().map(|of_col| of_col.as_ptr()).collect();
        let (tid, xmin, cmin, key) =
            (rows.tids()[row], rows.xmins()[row], rows.cmins()[row], rows.keys()[row].as_ptr());
        unsafe { sift_r3_rowbuf_add(to.0, tid, xmin, cmin, 0, key, cells.as_ptr(), elems.as_ptr())? };
    }
    Ok(core::mem::replace(&mut to.0, ptr::null_mut()))
}
