//! The pages of a table, kept in the rows of its chunk table.

use sift_host::SiftError;
use sift_page::{PageAt, PageId};

mod cache;
mod pages;

pub use cache::{CacheStats, CachedPage, ChunkRows, PageStore};
pub use pages::{NewPages, NewRows};

/// Stored data that is not what its place in the table says.
pub(crate) fn damaged(table: &str, at: Option<PageAt>, expected: PageId, found: &SiftError) -> SiftError {
    let PageId { kind, generation, .. } = expected;
    SiftError::corrupt_index(match at {
        Some(PageAt { block, .. }) => format!(
            "sift table \"{table}\": block {} is not a page of type {kind} and generation {generation}",
            block.as_u32()
        ),
        None => format!("sift index \"{table}\" segment {generation} is corrupted: {found}"),
    })
}

/// SQLite logs every overflow page touched by a write. Coalesce adjacent changed sectors only.
pub fn changes<'a>(before: &'a [u8], after: &'a [u8]) -> impl Iterator<Item = core::ops::Range<usize>> + 'a {
    const SECTOR: usize = 512;
    let mut different = before
        .chunks(SECTOR)
        .zip(after.chunks(SECTOR))
        .enumerate()
        .filter_map(|(i, (a, b))| (a != b).then_some(i))
        .peekable();
    core::iter::from_fn(move || {
        let start = different.next()?;
        let mut end = start + 1;
        while different.next_if_eq(&end).is_some() {
            end += 1;
        }
        Some(start * SECTOR..(end * SECTOR).min(after.len()))
    })
}
