//! What a scan hands to the executor for one slice of rows.

use core::ops::Range;

use sift_host::SiftError;

use crate::selection::Selection;
use crate::vec::{ColVec, Validity};

/// The columns of the current slice, numbered as the reads of the aggregate spec.
///
/// A column is asked for once per slice, not per row.
pub trait Columns {
    fn column(&self, at: usize) -> Result<ColVec<'_>, SiftError>;

    /// The rows whose value the statement's cast raises for, as a bitmap; `None` when there are none.
    fn raising(&self, _at: usize) -> Option<&[u64]> {
        None
    }
}

/// Where the storage finds the first row of a slice: a unit is a granule, or whatever the source reads at once.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SliceOrigin {
    pub unit: u32,
    pub first_row: u32,
}

#[derive(Clone, Copy)]
pub struct Batch<'a> {
    pub columns: &'a dyn Columns,
    pub selection: &'a Selection,
    /// Names each row for a later fetch; `None` when the plan reads nothing outside the batch.
    pub row_ids: Option<&'a [u64]>,
    /// `None` for a slice merged from several parts.
    pub origin: Option<SliceOrigin>,
}

impl core::fmt::Debug for Batch<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Batch")
            .field("origin", &self.origin)
            .field("rows", &self.selection.rows())
            .field("active", &self.selection.active())
            .finish_non_exhaustive()
    }
}

/// The elements of one array column for each row of a parent slice.
#[derive(Clone, Copy, Debug)]
pub struct ElementSpans<'a> {
    /// Row `r` has the elements from `ends[r - 1]`, or 0, up to `ends[r]`. A row that is not selected may have some
    /// too; the caller skips them.
    pub ends: &'a [u32],
    /// The rows that hold an array, so that an empty array differs from NULL and from another kind of value.
    pub arrays: Validity<'a>,
}

impl ElementSpans<'_> {
    #[inline]
    pub fn of(&self, row: usize) -> Option<Range<u32>> {
        let start = if row == 0 { 0 } else { *self.ends.get(row - 1)? };
        Some(start..*self.ends.get(row)?)
    }
}

/// A run of elements in the order of [`ElementSpans`]; a long array continues in the next batch.
#[derive(Clone, Copy, Debug)]
pub struct ElementBatch<'a> {
    pub elements: Batch<'a>,
    /// The position in [`ElementSpans`] of the first element.
    pub first: u32,
}
