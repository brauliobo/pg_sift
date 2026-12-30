//! Where the rows of an aggregation come from.

use sift_vec::{Batch, ElementBatch};

/// A scan that yields slices of rows. Dropping it closes it.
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

    /// Leaves out the rest of the current partition.
    fn skip_partition(&mut self);

    /// The error PostgreSQL raises for casting this value of the row.
    fn cast_error(&mut self, column: usize, row_id: u64) -> Self::Error;
}

/// Reads the elements of an array column for the slices of a parent source.
pub trait ElementSource {
    type Error;

    /// Starts on a parent slice; elements are read only for the rows it selects.
    fn open(&mut self, parent: &Batch<'_>) -> Result<(), Self::Error>;

    fn advance(&mut self) -> Result<bool, Self::Error>;

    fn batch(&self) -> ElementBatch<'_>;
}
