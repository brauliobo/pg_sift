//! Writes segments: the documents, the postings of each term, the dictionary, and which rows live.

mod live;
mod workspace;

pub use live::{RegionEnd, write_rank_rows, write_region_rows};
pub use workspace::{Spool, Workspace};
