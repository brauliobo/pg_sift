//! Writes segments: the documents, the postings of each term, the dictionary, and which rows live.

mod attributes;
mod buffer;
mod dictionary;
mod documents;
mod input;
mod live;
mod output;
mod positions;
mod postings;
mod runs;
mod segment;
mod stored;
mod temporary;
mod workspace;

pub use buffer::{Added, InvertedBuffer};
pub use live::{RegionEnd, write_rank_rows, write_region_rows};
pub use runs::{Run, RunInfo, RunInput, merge_runs, shrink_runs, write_sorted_runs};
pub use segment::{SegmentSpec, SegmentWriter, SuperblockSize, WriteLimits};
pub use temporary::{TemporaryFile, TemporaryReader};
pub use workspace::{Spool, SpoolMark, Workspace};
