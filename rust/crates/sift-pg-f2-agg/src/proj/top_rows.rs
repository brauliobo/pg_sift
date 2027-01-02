//! The best rows that a projection does not hold, kept until the scan returns them in order.

use super::merge::{Order, SortedRow, proj_phase_visit};
use crate::common::{PG_MAX_ALLOC_SIZE, host_free_ptr};
use crate::guard::{copy_opt, opt_slice, opt_slice_mut};
use crate::leaf::ops::RowMemory;
use core::{mem::size_of, ptr};
use sift_abi::heap::{sift_down, sift_up};
use sift_host::SiftError;
use sift_pg_agg_exec::f2_proj::CSiftCell;
use sift_pg_base::abi::consts::SIFT_MEM_EXACT_BLOCK;

#[derive(Copy, Clone, Debug)]
struct Kept {
    row: SortedRow,
    stale: bool,
}

/// A heap with the worst row on top, in memory that counts against `work_mem`.
#[derive(Debug)]
pub(crate) struct TopRows {
    memory: RowMemory,
    order: Order,
    /// How many rows to keep, or all of them when it is negative.
    limit: i64,
    kept: *mut Kept,
    count: usize,
    capacity: usize,
    over: bool,
    sorted: bool,
    next: usize,
}

/// What an allocation takes from the budget at most.
const fn growth(bytes: usize) -> usize {
    let bytes = ((bytes + 7) & !7).saturating_add(128);
    if bytes > SIFT_MEM_EXACT_BLOCK { bytes } else { SIFT_MEM_EXACT_BLOCK }
}

impl TopRows {
    pub(crate) fn new(order: Order, limit: i64) -> Result<Self, SiftError> {
        let memory = RowMemory::new()?;
        let (kept, count, capacity) = (ptr::null_mut(), 0, 0);
        Ok(Self { memory, order, limit, kept, count, capacity, over: false, sorted: false, next: 0 })
    }

    fn rows(&self) -> &[Kept] {
        // SAFETY: this many rows were written.
        unsafe { opt_slice(self.kept, self.count) }
    }

    fn rows_mut(&mut self) -> &mut [Kept] {
        // SAFETY: as in `rows`.
        unsafe { opt_slice_mut(self.kept, self.count) }
    }

    fn is_full(&self) -> bool {
        self.count as i64 == self.limit
    }

    /// The row that the next better one replaces, when as many rows as the limit are kept.
    pub(crate) fn worst(&self) -> Option<SortedRow> {
        self.rows().first().filter(|_| self.is_full()).map(|worst| worst.row)
    }

    /// Whether a row of a sorted source, and so perhaps the ones after it, belongs to the best ones.
    pub(crate) fn accepts(&self, row: &SortedRow) -> bool {
        self.limit != 0 && self.worst().is_none_or(|worst| self.order.compare(row, &worst).is_lt())
    }

    /// Keeps a copy of the row if it is one of the best. Returns false when the memory is used up: then rows are
    /// missing from now on.
    pub(crate) fn add(&mut self, row: SortedRow, stale: bool) -> Result<bool, SiftError> {
        proj_phase_visit(24);
        if self.over || !self.accepts(&row) {
            return Ok(!self.over);
        }
        self.over = !self.keep(row, stale)? || self.memory.is_full();
        Ok(!self.over)
    }

    fn keep(&mut self, row: SortedRow, stale: bool) -> Result<bool, SiftError> {
        let replace = self.is_full();
        let grow = !replace && self.count == self.capacity;
        let capacity = if grow { self.capacity.saturating_mul(2).max(16) } else { self.capacity };
        let cells = row.cells();
        let texts = cells.iter().filter(|cell| !cell.isnull && !cell.s.is_null()).map(|cell| cell.slen as usize);
        let bytes = texts.fold(size_of_val(cells), usize::saturating_add);
        if bytes > PG_MAX_ALLOC_SIZE || capacity > PG_MAX_ALLOC_SIZE / size_of::<Kept>() {
            return Ok(false);
        }
        let list = if grow { growth(capacity * size_of::<Kept>()) } else { 0 };
        if self.memory.would_exceed(growth(bytes).saturating_add(list)) {
            return Ok(false);
        }
        // SAFETY: grows `self.kept` within PG memory and replaces or appends the newly copied row.
        unsafe {
            if grow {
                let list = self.memory.alloc(capacity * size_of::<Kept>())?.cast::<Kept>();
                copy_opt(self.kept, list, self.count);
                host_free_ptr(self.kept);
                (self.kept, self.capacity) = (list, capacity);
            }
            let (order, kept) = (self.order, Kept { row: self.copy(&row, bytes)?, stale });
            let worse = |a: &Kept, b: &Kept| order.compare(&a.row, &b.row).is_gt();
            if replace {
                let old = core::mem::replace(&mut self.rows_mut()[0], kept);
                host_free_ptr(old.row.cells().as_ptr().cast_mut());
                sift_down(self.rows_mut(), 0, worse);
            } else {
                opt_slice_mut(self.kept, self.count + 1)[self.count] = kept;
                self.count += 1;
                sift_up(self.rows_mut(), worse);
            }
        }
        Ok(true)
    }

    /// Copies a row of `bytes` bytes together with its texts.
    fn copy(&self, row: &SortedRow, bytes: usize) -> Result<SortedRow, SiftError> {
        proj_phase_visit(25);
        let cells = row.cells();
        let copy = self.memory.alloc(bytes)?.cast::<CSiftCell>();
        // SAFETY: the allocation has room for the cells and all their texts.
        unsafe {
            let cell_bytes = cells.len() * size_of::<CSiftCell>();
            let (dst_cells, mut text) = opt_slice_mut(copy.cast::<u8>(), bytes).split_at_mut(cell_bytes);
            copy_opt(cells.as_ptr(), dst_cells.as_mut_ptr().cast(), cells.len());
            for cell in opt_slice_mut(copy, cells.len()) {
                (cell.xp, cell.xplen) = (ptr::null(), 0);
                if !cell.isnull && !cell.s.is_null() {
                    let length = cell.slen as usize;
                    let (dst, rest) = text.split_at_mut(length);
                    dst.copy_from_slice(opt_slice(cell.s.cast::<u8>(), length));
                    cell.s = dst.as_ptr().cast();
                    text = rest;
                }
            }
            Ok(SortedRow::new(row.tid, opt_slice(copy, cells.len())))
        }
    }

    /// Sorts the kept rows, before they are read.
    pub(crate) fn sort(&mut self) {
        if !core::mem::replace(&mut self.sorted, true) {
            let order = self.order;
            sift_host::sort::sort_unstable_by(self.rows_mut(), &mut |a, b| order.compare(&a.row, &b.row));
        }
    }

    pub(crate) fn next_row(&mut self) -> Option<SortedRow> {
        let row = self.rows().get(self.next)?.row;
        self.next += 1;
        Some(row)
    }

    /// Whether the columns of the row that `next_row` returned last changed after the projection was built.
    pub(crate) fn is_stale(&self) -> bool {
        self.next.checked_sub(1).and_then(|last| self.rows().get(last)).is_some_and(|row| row.stale)
    }

    pub(crate) fn end(self) {
        self.memory.end();
    }
}
