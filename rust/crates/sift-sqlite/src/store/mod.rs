//! The pages of a table, kept in the rows of its chunk table.

use sift_host::SiftError;
use sift_page::{PageAt, PageId};

mod cache;
mod pages;

pub use cache::{CacheStats, CachedPage, ChunkRows, PageStore};
pub use pages::{NewPages, NewRows};

/// Stored data that is not what its place in the table says.
pub(crate) fn damaged(table: &str, at: Option<PageAt>, expected: PageId, found: &SiftError) -> SiftError {
    let what = at.map(|PageAt { block, .. }| {
        let (block, PageId { kind, generation, .. }) = (block.as_u32(), expected);
        format!("block {block} is not a page of type {kind} and generation {generation}")
    });
    SiftError::corrupt_index(format!("sift table \"{table}\": {}", what.unwrap_or_else(|| found.to_string())))
}
