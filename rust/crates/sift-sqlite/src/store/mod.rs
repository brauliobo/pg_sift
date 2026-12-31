//! The pages of a table, kept in the rows of its chunk table.

mod cache;
mod pages;

pub use cache::{CacheStats, CachedPage, ChunkRows, PageStore};
pub use pages::{NewPages, NewRows};
