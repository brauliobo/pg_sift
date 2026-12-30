//! Where the rows of an aggregation come from.

use sift_vec::{Batch, ElementBatch, ElementSpans};

/// A scan that yields slices of rows the snapshot sees. Dropping it closes it.
pub trait BatchSource {
    type Error;

    /// Moves to the next slice that has a selected row; `false` at the end.
    fn advance(&mut self) -> Result<bool, Self::Error>;

    /// The current slice. Only valid after [`advance`](Self::advance) returned `true`.
    fn batch(&self) -> Batch<'_>;

    /// Reads more columns of the current slice, for its selected rows.
    fn load(&mut self, columns: &[usize]) -> Result<(), Self::Error>;

    /// Narrows the selection of the current slice to the rows whose bit is set.
    fn select(&mut self, keep: &[u64]);

    /// The smallest and largest value of a column in the unit of the current slice. `None` when unknown, for a
    /// slice without an origin, and while pending updates touch the column in that unit, since the stored bounds
    /// may then be wrong.
    fn bounds(&self, column: usize) -> Option<(i64, i64)>;

    /// Leaves out the rest of the current partition, for a source that can; others still yield its rows.
    fn skip_partition(&mut self);

    /// The error PostgreSQL raises for casting this value of the row.
    fn cast_error(&mut self, column: usize, row_id: u64) -> Self::Error;
}

/// A source that also yields the elements of its array columns, which live no longer than the slice.
///
/// Rows whose elements the storage cannot represent are read from the heap by the source, not by the caller.
pub trait ElementSource: BatchSource {
    /// The elements each row of the current slice has in an array column.
    fn spans(&self, array: usize) -> ElementSpans<'_>;

    /// Moves an array column to the batch that starts at the element `first` of its spans.
    fn load_elements(&mut self, array: usize, first: u32) -> Result<(), Self::Error>;

    /// The batch of the last [`load_elements`](Self::load_elements) for this array column.
    fn elements(&self, array: usize) -> ElementBatch<'_>;
}
