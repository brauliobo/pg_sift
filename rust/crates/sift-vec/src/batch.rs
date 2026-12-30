//! What a scan hands to the executor for one slice of rows.

use sift_host::SiftError;

use crate::selection::Selection;
use crate::vec::ColVec;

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

/// Array elements of the selected rows of a parent slice.
#[derive(Clone, Copy, Debug)]
pub struct ElementBatch<'a> {
    pub elements: Batch<'a>,
    /// The row of the parent slice each element belongs to, ascending.
    pub parents: &'a [u16],
}
