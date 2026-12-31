//! The pages of a table, kept in the rows of its chunk table.

mod cache;

pub use cache::{CacheStats, CachedPage, ChunkRows, PageStore};
