#![deny(unsafe_code)]
//! The SQLite extension.

#[cfg(feature = "extension")]
mod facet_table;
pub mod facets;
pub mod highlight;
pub mod merge;
pub mod search;
pub mod store;
#[cfg(feature = "extension")]
mod sys;
pub mod write;
