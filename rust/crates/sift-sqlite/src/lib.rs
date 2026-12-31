//! The SQLite extension.

#[cfg(feature = "extension")]
extern crate old_engine as _;

#[cfg(feature = "extension")]
mod facet_table;
pub mod facets;
pub mod merge;
pub mod search;
pub mod store;
#[cfg(feature = "extension")]
mod sys;
pub mod write;
